//! DAG 节点属性检查器四个子页签（来源 / 步骤 / 依赖 / 产物）。

use super::*;

impl WorkspacePreview {
    /// 渲染选中 DAG 节点的 4 标签配置面板（无日志）。
    pub(super) fn render_job_inspector(
        &self,
        state: &CicdState,
        pipe: &PipelineSpec,
        job: &JobSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let jid = job.id.clone();
        let jid_toggle = jid.clone();
        let jid_edit = jid.clone();
        let jid_del = jid.clone();
        let active_tab = state.inspector_tab.min(3);

        let header = v_flex()
            .flex_shrink_0()
            .border_b_1()
            .border_color(t.border)
            .child(
                h_flex()
                    .px_3()
                    .pt_2p5()
                    .pb_2()
                    .gap_2()
                    .items_center()
                    .child(
                        shell::icon(job_icon_name(job))
                            .size(px(15.))
                            .text_color(t.primary)
                            .flex_shrink_0(),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(job.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(ts.micro)
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.muted_foreground)
                                    .child(job.id.clone()),
                            ),
                    )
                    .child(
                        Switch::new("insp-job-enabled")
                            .checked(job.enabled)
                            .disabled(busy)
                            .on_click(cx.listener(move |v, on: &bool, _, cx| {
                                let mut linked_cnt = 0usize;
                                if let Some(o) = &mut v.ops {
                                    let smart = o.cicd.smart_link_select;
                                    if let Some(p) = o.cicd.active_pipeline_mut() {
                                        linked_cnt = cicd_v2::set_job_enabled_smart(
                                            &mut p.jobs,
                                            &jid_toggle,
                                            *on,
                                            smart,
                                        )
                                        .len();
                                    }
                                }
                                let msg = if linked_cnt > 0 {
                                    format!(
                                        "已更新节点启用状态（联动调整 {linked_cnt} 个关联节点）"
                                    )
                                } else {
                                    "已更新节点启用状态".into()
                                };
                                v.persist_cicd_config_v2(&msg, cx);
                            })),
                    )
                    .child(
                        Button::new("insp-job-edit-meta")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("pencil").size(px(12.)))
                            .tooltip("编辑节点名称、分组、重试与超时")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_edit_job_meta_dialog(jid_edit.clone(), w, cx);
                            })),
                    )
                    .child(
                        Button::new("insp-job-delete")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("删除节点并清理相关依赖边")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    if let Some(p) = o.cicd.active_pipeline_mut() {
                                        p.jobs.retain(|j| j.id != jid_del);
                                        for j in &mut p.jobs {
                                            j.needs.retain(|d| d.job_id != jid_del);
                                        }
                                    }
                                    o.cicd.selected_job_id = None;
                                }
                                v.persist_cicd_config_v2("已删除 DAG 节点", cx);
                            })),
                    ),
            )
            .child({
                let steps_lbl = format!("步骤 ({})", job.steps.len());
                let deps_lbl = format!("依赖 ({})", job.needs.len());
                let owner_tab = cx.weak_entity();
                h_flex().px_2p5().pb_2().child(shell::segmented_bar(
                    "insp-tab-seg",
                    &["基本与源码", &steps_lbl, &deps_lbl, "产物"],
                    usize::from(active_tab),
                    move |ix, _, cx| {
                        let tab_i = ix as u8;
                        let _ = owner_tab.update(cx, |v, cx| {
                            if let Some(o) = &mut v.ops
                                && o.cicd.inspector_tab != tab_i
                            {
                                o.cicd.inspector_tab = tab_i;
                                cx.notify();
                            }
                        });
                    },
                ))
            });

        let body = match active_tab {
            0 => self.render_job_tab_source(state, pipe, job, cx),
            1 => self.render_job_tab_steps(state, job, cx),
            2 => self.render_job_tab_deps(pipe, job, busy, cx),
            _ => self.render_job_tab_artifacts(job, busy, cx),
        };

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("insp-job-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(v_flex().w_full().min_w_0().p_3().gap_3().child(body)),
            )
    }

    /// Tab 0：基本属性、仓库绑定、源码来源（工作树/分支/挑提交）与策略覆写。
    fn render_job_tab_source(
        &self,
        state: &CicdState,
        pipe: &PipelineSpec,
        job: &JobSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let jid = job.id.clone();
        let repo_keys: Vec<String> = state.choices.keys().cloned().collect();
        let bound_label = job
            .repo_binding
            .as_ref()
            .map(|b| b.repo_rel.clone())
            .unwrap_or_else(|| "无仓任务".into());
        let owner_repo = cx.weak_entity();
        let jid_repo = jid.clone();

        let mut col = v_flex().w_full().gap_3();
        let bound_tip = bound_label.clone();
        col = col.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .p_2p5()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("绑定仓库"),
                )
                .child(
                    Button::new("insp-repo-dd")
                        .small()
                        .outline()
                        .icon(shell::icon("folder-git-2").size(px(12.)))
                        .label(truncate_chars(&bound_label, 34))
                        .tooltip(bound_tip)
                        .disabled(busy)
                        .dropdown_menu(move |mut menu, _, _| {
                            let o_none = owner_repo.clone();
                            let j_none = jid_repo.clone();
                            menu = menu
                                .item(PopupMenuItem::new("无仓任务（纯运维/通知/审批）").on_click(
                                    move |_, _, cx| {
                                        let _ = o_none.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == j_none)
                                            {
                                                j.repo_binding = None;
                                            }
                                            v.persist_cicd_config_v2("已解除节点仓库绑定", cx);
                                        });
                                    },
                                ))
                                .separator();
                            for rk in &repo_keys {
                                let o = owner_repo.clone();
                                let j = jid_repo.clone();
                                let r = rk.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(rk.clone())
                                        .icon(shell::menu_icon("folder-git-2"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(o) = &mut v.ops
                                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                                    && let Some(jj) =
                                                        p.jobs.iter_mut().find(|x| x.id == j)
                                                {
                                                    jj.repo_binding = Some(cicd_v2::RepoBinding {
                                                        repo_rel: r.clone(),
                                                        dev_branch: None,
                                                        remote_name: "origin".into(),
                                                        reusable_deploy_dir: None,
                                                        pull_before_build: None,
                                                        dirty_policy: None,
                                                    });
                                                }
                                                v.persist_cicd_config_v2("已更新节点绑定仓库", cx);
                                            });
                                        }),
                                );
                            }
                            menu.scrollable(true).max_h(px(360.))
                        }),
                ),
        );

        if let Some(ref rb) = job.repo_binding {
            let choices = state.choices.get(&rb.repo_rel).cloned().unwrap_or_default();
            let src_label = state
                .sources
                .get(&rb.repo_rel)
                .map(CicdSource::label)
                .unwrap_or_else(|| "默认主检出".into());
            let owner_src = cx.weak_entity();
            let rel_src = rb.repo_rel.clone();
            let rel_picker = rb.repo_rel.clone();
            let jid_pull = jid.clone();
            let jid_dirty = jid.clone();
            let jid_rb_edit = jid.clone();

            col = col.child(
                v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("本次构建源码来源"),
                    )
                    .child(
                        Button::new("insp-src-dd")
                            .small()
                            .outline()
                            .icon(shell::icon("git-branch").size(px(12.)))
                            .label(truncate_chars(&src_label, 34))
                            .tooltip(src_label.clone())
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                let o_pick = owner_src.clone();
                                let rp = rel_picker.clone();
                                menu = menu
                                    .item(
                                        PopupMenuItem::new("发布分支 / 挑提交（对比线上版本）…")
                                            .icon(shell::menu_icon("git-branch"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_pick.update(cx, |v, cx| {
                                                    v.open_release_branch_dialog_for_repo(
                                                        rp.clone(),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("── 本地检出 / 工作树 ──")
                                            .disabled(true),
                                    );
                                for co in &choices.checkouts {
                                    let (o, rel, path, lbl) = (
                                        owner_src.clone(),
                                        rel_src.clone(),
                                        co.path.clone(),
                                        co.label.clone(),
                                    );
                                    menu = menu.item(
                                        PopupMenuItem::new(co.label.clone())
                                            .icon(shell::menu_icon("folder-git-2"))
                                            .on_click(move |_, _, cx| {
                                                let _ = o.update(cx, |v, cx| {
                                                    if let Some(ops) = &mut v.ops {
                                                        ops.cicd.sources.insert(
                                                            rel.clone(),
                                                            CicdSource::CurrentCheckout {
                                                                path: path.clone(),
                                                                label: lbl.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    }
                                                });
                                            }),
                                    );
                                }
                                if !choices.branches.is_empty() {
                                    menu = menu.separator().item(
                                        PopupMenuItem::new("── 本地分支（隔离构建）──")
                                            .disabled(true),
                                    );
                                    for br in &choices.branches {
                                        let (o, rel, bn) =
                                            (owner_src.clone(), rel_src.clone(), br.clone());
                                        menu = menu.item(
                                            PopupMenuItem::new(br.clone())
                                                .icon(shell::menu_icon("git-branch"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o.update(cx, |v, cx| {
                                                        if let Some(ops) = &mut v.ops {
                                                            ops.cicd.sources.insert(
                                                                rel.clone(),
                                                                CicdSource::LocalBranch {
                                                                    branch: bn.clone(),
                                                                },
                                                            );
                                                            cx.notify();
                                                        }
                                                    });
                                                }),
                                        );
                                    }
                                }
                                menu.scrollable(true).max_h(px(340.))
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(ts.caption)
                                    .text_color(t.muted_foreground)
                                    .child("构建前拉取远程 (ff-only)"),
                            )
                            .child({
                                let vals = [None, Some(true), Some(false)];
                                let cur_idx = vals
                                    .iter()
                                    .position(|&x| x == rb.pull_before_build)
                                    .unwrap_or(0);
                                let owner_p = cx.weak_entity();
                                let j_s = jid_pull.clone();
                                shell::segmented_bar(
                                    "insp-rb-pull-seg",
                                    &["继承全局", "开启", "关闭"],
                                    cur_idx,
                                    move |ix, _, cx| {
                                        let Some(&val) = vals.get(ix) else { return };
                                        let jj = j_s.clone();
                                        let _ = owner_p.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == jj)
                                                && let Some(ref mut r) = j.repo_binding
                                            {
                                                r.pull_before_build = val;
                                            }
                                            v.persist_cicd_config_v2("已更新节点拉取策略", cx);
                                        });
                                    },
                                )
                                .disabled(busy)
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(ts.caption)
                                    .text_color(t.muted_foreground)
                                    .child("未提交变更策略"),
                            )
                            .child({
                                let vals = [
                                    None,
                                    Some(DirtyPolicyV2::Fail),
                                    Some(DirtyPolicyV2::DiscardAndContinue),
                                    Some(DirtyPolicyV2::KeepAndBuild),
                                ];
                                let cur_idx =
                                    vals.iter().position(|&x| x == rb.dirty_policy).unwrap_or(0);
                                let owner_d = cx.weak_entity();
                                let j_s = jid_dirty.clone();
                                shell::segmented_bar(
                                    "insp-rb-dirty-seg",
                                    &["继承", "失败", "丢弃", "保留"],
                                    cur_idx,
                                    move |ix, _, cx| {
                                        let Some(&val) = vals.get(ix) else { return };
                                        let jj = j_s.clone();
                                        let _ = owner_d.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == jj)
                                                && let Some(ref mut r) = j.repo_binding
                                            {
                                                r.dirty_policy = val;
                                            }
                                            v.persist_cicd_config_v2("已更新节点脏策略", cx);
                                        });
                                    },
                                )
                                .disabled(busy)
                            }),
                    )
                    .child(
                        h_flex()
                            .pt_1()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(ts.caption)
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.muted_foreground)
                                    .truncate()
                                    .child(format!(
                                        "远端 {} · 开发分支 {}",
                                        rb.remote_name,
                                        rb.dev_branch.as_deref().unwrap_or("自动")
                                    )),
                            )
                            .child(
                                Button::new("insp-rb-edit")
                                    .xsmall()
                                    .ghost()
                                    .label("编辑源码选项…")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_edit_repo_binding_dialog(jid_rb_edit.clone(), w, cx);
                                    })),
                            ),
                    ),
            );
        }

        let stage_choices = cicd_v2::ordered_stages(&pipe.stages);
        let cur_stage_label = job
            .stage_id
            .as_deref()
            .and_then(|sid| {
                stage_choices
                    .iter()
                    .find(|s| s.id == sid)
                    .map(|s| s.name.clone())
            })
            .or_else(|| job.stage_id.clone())
            .unwrap_or_else(|| "未分配阶段".into());
        let owner_stage = cx.weak_entity();
        let jid_stage = jid.clone();
        let jid_meta2 = jid.clone();
        let can_split_2 = cicd_v2::can_split_job(job, cicd_v2::JobSplitMode::BuildUploadAndDeploy);
        let can_split_3 =
            cicd_v2::can_split_job(job, cicd_v2::JobSplitMode::BuildUploadDeployThreeStage);
        let shared_lock_peers = job
            .resource_group
            .as_deref()
            .filter(|g| !g.trim().is_empty())
            .map(|grp| {
                pipe.jobs
                    .iter()
                    .filter(|other| {
                        other.enabled
                            && other.id != job.id
                            && other.resource_group.as_deref() == Some(grp)
                    })
                    .count()
            })
            .unwrap_or(0);
        let jid_split2 = jid.clone();
        let jid_split3 = jid;
        col.when(!stage_choices.is_empty(), |c| {
            c.child(
                v_flex()
                    .gap_1p5()
                    .p_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("所属矩阵阶段列"),
                    )
                    .child(
                        Button::new("insp-stage-dd")
                            .small()
                            .outline()
                            .icon(shell::icon("columns-3").size(px(12.)))
                            .label(cur_stage_label)
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                for sc in &stage_choices {
                                    let o = owner_stage.clone();
                                    let j_id = jid_stage.clone();
                                    let s_id = sc.id.clone();
                                    let lbl = format!(
                                        "{}（{}）",
                                        sc.name,
                                        if sc.barrier { "栅栏" } else { "流式" }
                                    );
                                    menu = menu.item(PopupMenuItem::new(lbl).on_click(
                                        move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                let mut err_msg = None;
                                                if let Some(ops) = &mut v.ops
                                                    && let Some(p) = ops.cicd.active_pipeline_mut()
                                                    && let Err(e) = cicd_v2::move_job_to_stage(
                                                        &p.stages,
                                                        &mut p.jobs,
                                                        &j_id,
                                                        Some(s_id.clone()),
                                                        None,
                                                    )
                                                {
                                                    err_msg =
                                                        Some(format!("无法移动阶段列：{}", e.message));
                                                }
                                                if let Some(msg) = err_msg {
                                                    v.error = Some(msg);
                                                    cx.notify();
                                                } else {
                                                    v.persist_cicd_config_v2("已更新节点阶段列", cx);
                                                }
                                            });
                                        },
                                    ));
                                }
                                menu
                            }),
                    ),
            )
        })
        .child(
            v_flex()
                .gap_1p5()
                .p_2p5()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .child(
                    h_flex()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("调度与容错"),
                        )
                        .child(
                            Button::new("insp-meta-edit2")
                                .xsmall()
                                .ghost()
                                .label("编辑分组与重试…")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_edit_job_meta_dialog(jid_meta2.clone(), w, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(ts.caption)
                        .text_color(t.muted_foreground)
                        .child(format!(
                            "组件分组: {} · 互斥组: {} · 重试: {} 次 / {}s · 超时: {}",
                            job.group_key.as_deref().unwrap_or("无"),
                            job.resource_group.as_deref().unwrap_or("无（并行）"),
                            job.retry.max_retries,
                            job.retry.backoff_secs,
                            job.timeout_secs
                                .map(|s| format!("{s}s"))
                                .unwrap_or_else(|| "默认".into())
                        )),
                )
                .when(shared_lock_peers > 0, |c| {
                    c.child(shell::dialog_notice(
                        "triangle-alert",
                        format!(
                            "另有 {shared_lock_peers} 个已启用节点共享同一互斥组，它们将严格串行执行；清空互斥组即可由三池并发调度。"
                        ),
                        shell::Tone::Warning,
                        cx,
                    ))
                })
                .when_some(job.condition.as_ref(), |c, cond| {
                    c.child(
                        div()
                            .text_size(ts.caption)
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .child(format!("if: {cond}")),
                    )
                }),
        )
        .when(can_split_2 || can_split_3, |c| {
            c.child(
                v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.primary.opacity(0.32))
                    .bg(t.primary.opacity(0.05))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("节点细粒度拆分"),
                    )
                    .child(
                        div()
                            .text_size(ts.caption)
                            .text_color(t.muted_foreground)
                            .whitespace_normal()
                            .child("将本节点原位拆分为独立 DAG 节点并自动重写表达式与依赖边，不改动其余节点。"),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .when(can_split_2, |r| {
                                r.child(
                                    Button::new("insp-job-split2")
                                        .xsmall()
                                        .primary()
                                        .icon(shell::icon("scissors").size(px(11.)))
                                        .label("拆为 2 段（构建上传 + 部署）")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let mut res = Ok(Vec::new());
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                            {
                                                res = cicd_v2::split_job_in_pipeline(
                                                    &mut p.jobs,
                                                    &jid_split2,
                                                    cicd_v2::JobSplitMode::BuildUploadAndDeploy,
                                                );
                                                if let Ok(ref ids) = res {
                                                    o.cicd.selected_job_id = ids.first().cloned();
                                                }
                                            }
                                            match res {
                                                Ok(ids) => v.persist_cicd_config_v2(
                                                    &format!("已拆分为：{}", ids.join(" → ")),
                                                    cx,
                                                ),
                                                Err(e) => {
                                                    v.error = Some(e.message);
                                                    cx.notify();
                                                }
                                            }
                                        })),
                                )
                            })
                            .when(can_split_3, |r| {
                                r.child(
                                    Button::new("insp-job-split3")
                                        .xsmall()
                                        .outline()
                                        .icon(shell::icon("scissors").size(px(11.)))
                                        .label("拆为 3 段（构建 → 上传 → 部署）")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let mut res = Ok(Vec::new());
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                            {
                                                res = cicd_v2::split_job_in_pipeline(
                                                    &mut p.jobs,
                                                    &jid_split3,
                                                    cicd_v2::JobSplitMode::BuildUploadDeployThreeStage,
                                                );
                                                if let Ok(ref ids) = res {
                                                    o.cicd.selected_job_id = ids.first().cloned();
                                                }
                                            }
                                            match res {
                                                Ok(ids) => v.persist_cicd_config_v2(
                                                    &format!("已拆分为：{}", ids.join(" → ")),
                                                    cx,
                                                ),
                                                Err(e) => {
                                                    v.error = Some(e.message);
                                                    cx.notify();
                                                }
                                            }
                                        })),
                                )
                            }),
                    ),
            )
        })
    }

    /// Tab 1：有序步骤列表（支持拖拽重排、上下微调、启停开关、VersionBump 显式推送警示与参数弹窗）。
    fn render_job_tab_steps(
        &self,
        state: &CicdState,
        job: &JobSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let allow_push = state.config_v2.runner.allow_ci_git_push;
        let jid = job.id.clone();
        let owner_add = cx.weak_entity();
        let jid_add = jid.clone();
        let group_job = jid.clone();
        let total = job.steps.len();

        let mut col = v_flex().w_full().gap_2();
        col = col.child(
            h_flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_size(ts.caption)
                        .text_color(t.muted_foreground)
                        .child("拖拽卡片或使用 ↑/↓ 调整步骤顺序"),
                )
                .child(
                    Button::new("insp-compose")
                        .xsmall()
                        .outline()
                        .label("步骤组")
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.edit_composition(group_job.clone(), w, cx)
                        })),
                )
                .child(
                    Button::new("insp-add-step")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("plus").size(px(11.)))
                        .label("添加步骤")
                        .disabled(busy)
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = menu.label("选择步骤类型");
                            for (key, lbl, maker) in ALL_STEP_KINDS {
                                let o = owner_add.clone();
                                let jj = jid_add.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(lbl)
                                        .icon(shell::menu_icon("plus"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops
                                                    && let Some(p) = ops.cicd.active_pipeline_mut()
                                                    && let Some(j) =
                                                        p.jobs.iter_mut().find(|x| x.id == jj)
                                                {
                                                    let sid = next_unique_step_id(j, key);
                                                    let kind = maker();
                                                    let is_bump =
                                                        matches!(kind, StepKind::VersionBump(_));
                                                    j.steps.push(StepSpec {
                                                        id: sid.clone(),
                                                        name: kind.label().into(),
                                                        enabled: !is_bump,
                                                        phase: StepPhase::Auto,
                                                        condition: None,
                                                        continue_on_error: false,
                                                        timeout_secs: None,
                                                        kind,
                                                    });
                                                    ops.cicd.expanded_step_id = Some(sid);
                                                }
                                                v.persist_cicd_config_v2("已添加节点步骤", cx);
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                ),
        );

        if job.steps.is_empty() {
            col = col.child(shell::empty(
                "list-checks",
                "暂无步骤",
                "点击右上角「添加步骤」构建该节点的执行链。",
                cx,
            ));
            return col;
        }

        for (sidx, step) in job.steps.iter().enumerate() {
            let sid = step.id.clone();
            let expanded = state.expanded_step_id.as_deref() == Some(sid.as_str());
            let j_en = jid.clone();
            let s_en = sid.clone();
            let j_exp = jid.clone();
            let s_exp = sid.clone();
            let j_edit = jid.clone();
            let s_edit = sid.clone();
            let j_del = jid.clone();
            let s_del = sid.clone();
            let j_up = jid.clone();
            let j_dn = jid.clone();
            let j_drop = jid.clone();
            let drag_payload = DraggedStep {
                job_id: jid.clone(),
                step_idx: sidx,
            };
            let drag_name = step.name.clone();
            let drag_kind = step.kind.label();
            let summary = step_summary_line(step);
            let is_bump = match &step.kind {
                StepKind::VersionBump(v) => Some(v.clone()),
                _ => None,
            };
            let _ = j_exp;

            let mut card = v_flex()
                .id(SharedString::from(format!("insp-step-card-{jid}-{sid}")))
                .w_full()
                .p_2()
                .gap_1p5()
                .rounded(px(8.))
                .border_1()
                .border_color(if expanded {
                    t.primary.opacity(0.45)
                } else {
                    t.border
                })
                .bg(if step.enabled {
                    t.background
                } else {
                    t.muted.opacity(0.32)
                })
                .when(!busy, |el| {
                    el.on_drag(drag_payload, move |_, _, _, cx| {
                        let nm = drag_name.clone();
                        cx.new(|_| DraggedStepPreview {
                            name: nm,
                            kind_label: drag_kind,
                        })
                    })
                    .drag_over::<DraggedStep>(|style, _, _, cx| {
                        style
                            .border_t_2()
                            .border_color(cx.theme().primary)
                            .bg(cx.theme().primary.opacity(0.05))
                    })
                    .on_drop(cx.listener(
                        move |v, drag: &DraggedStep, _, cx| {
                            if drag.job_id == j_drop && drag.step_idx != sidx {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_drop)
                                    && drag.step_idx < j.steps.len()
                                    && sidx < j.steps.len()
                                {
                                    let item = j.steps.remove(drag.step_idx);
                                    j.steps.insert(sidx, item);
                                }
                                v.persist_cicd_config_v2("已调整步骤顺序", cx);
                            }
                        },
                    ))
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(ts.micro)
                                .font_family(t.mono_font_family.clone())
                                .font_features(shell::tabular_figures())
                                .text_color(t.muted_foreground)
                                .child(format!("#{}", sidx + 1)),
                        )
                        .child(shell::badge(step.kind.label(), shell::Tone::Neutral, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(step.name.clone()),
                        )
                        .child(
                            Switch::new(SharedString::from(format!("insp-step-en-{jid}-{sid}")))
                                .checked(step.enabled)
                                .disabled(busy)
                                .on_click(cx.listener(move |v, on: &bool, _, cx| {
                                    if let Some(o) = &mut v.ops
                                        && let Some(p) = o.cicd.active_pipeline_mut()
                                        && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_en)
                                        && let Some(s) = j.steps.iter_mut().find(|x| x.id == s_en)
                                    {
                                        s.enabled = *on;
                                    }
                                    v.persist_cicd_config_v2("已更新步骤启用状态", cx);
                                })),
                        ),
                );

            if let Some(ref vb) = is_bump {
                let j_push = jid.clone();
                let s_push = sid.clone();
                card = card.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded(px(6.))
                        .bg(t.warning.opacity(0.08))
                        .border_1()
                        .border_color(t.warning.opacity(0.32))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(shell::badge(
                                    if step.enabled {
                                        "已开启升位"
                                    } else {
                                        "显式可选 · 默认关闭"
                                    },
                                    if step.enabled {
                                        shell::Tone::Primary
                                    } else {
                                        shell::Tone::Warning
                                    },
                                    cx,
                                ))
                                .child(
                                    Checkbox::new(SharedString::from(format!(
                                        "insp-bump-push-{jid}-{sid}"
                                    )))
                                    .label("自动 commit & push")
                                    .checked(vb.auto_commit_push)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                            && let Some(j) =
                                                p.jobs.iter_mut().find(|x| x.id == j_push)
                                            && let Some(s) =
                                                j.steps.iter_mut().find(|x| x.id == s_push)
                                            && let StepKind::VersionBump(ref mut inner) = s.kind
                                        {
                                            inner.auto_commit_push = *val;
                                        }
                                        v.persist_cicd_config_v2("已更新版本升位推送开关", cx);
                                    })),
                                ),
                        )
                        .when(!allow_push && vb.auto_commit_push, |wbox| {
                            wbox.child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(ts.caption)
                                            .text_color(t.warning)
                                            .whitespace_normal()
                                            .child("全局推送保护未开启，运行时将拦截自动推送。"),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "insp-bump-runner-{jid}-{sid}"
                                        )))
                                        .xsmall()
                                        .outline()
                                        .label("去开启")
                                        .on_click(
                                            cx.listener(|v, _, w, cx| {
                                                v.open_ops_cicd_config(
                                                    CicdConfigSection::Runner,
                                                    w,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            )
                        }),
                );
            }

            card = card.child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("insp-step-exp-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(
                                shell::icon(if expanded {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                })
                                .size(px(11.)),
                            )
                            .label(if expanded { "收起" } else { "详情" })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    if o.cicd.expanded_step_id.as_deref() == Some(s_exp.as_str()) {
                                        o.cicd.expanded_step_id = None;
                                    } else {
                                        o.cicd.expanded_step_id = Some(s_exp.clone());
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("insp-step-edit-{jid}-{sid}")))
                            .xsmall()
                            .outline()
                            .label("编辑参数…")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_edit_step_dialog(j_edit.clone(), s_edit.clone(), w, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(SharedString::from(format!("insp-step-up-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("arrow-up").size(px(11.)))
                            .disabled(busy || sidx == 0)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_up)
                                    && sidx > 0
                                    && sidx < j.steps.len()
                                {
                                    j.steps.swap(sidx - 1, sidx);
                                }
                                v.persist_cicd_config_v2("已上移步骤", cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("insp-step-dn-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("arrow-down").size(px(11.)))
                            .disabled(busy || sidx + 1 >= total)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_dn)
                                    && sidx + 1 < j.steps.len()
                                {
                                    j.steps.swap(sidx, sidx + 1);
                                }
                                v.persist_cicd_config_v2("已下移步骤", cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("insp-step-del-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(11.)))
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_del)
                                {
                                    j.steps.retain(|s| s.id != s_del);
                                }
                                v.persist_cicd_config_v2("已删除步骤", cx);
                            })),
                    ),
            );

            if expanded {
                card = card.child(
                    v_flex()
                        .w_full()
                        .p_2()
                        .gap_1()
                        .rounded(px(6.))
                        .bg(t.muted.opacity(0.24))
                        .child(
                            div()
                                .text_size(ts.micro)
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .child(format!(
                                    "id={} · 阶段={}{}",
                                    step.id,
                                    step.phase.label(),
                                    if step.continue_on_error {
                                        " · 失败继续"
                                    } else {
                                        ""
                                    }
                                )),
                        )
                        .child(
                            div()
                                .text_size(ts.caption)
                                .font_family(t.mono_font_family.clone())
                                .whitespace_normal()
                                .child(summary),
                        ),
                );
            }
            col = col.child(card);
        }
        col
    }

    /// Tab 2：与画布拉线双向同步的 DAG 前置依赖勾选列表（实时防环禁用）。
    fn render_job_tab_deps(
        &self,
        pipe: &PipelineSpec,
        job: &JobSpec,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let jid = job.id.clone();
        let mut col = v_flex().w_full().gap_2();
        col = col.child(shell::dialog_notice(
            "info",
            "勾选前置依赖与画布拉线实时双向同步；会形成循环依赖的节点已自动禁用。",
            shell::Tone::Neutral,
            cx,
        ));
        let others: Vec<&JobSpec> = pipe.jobs.iter().filter(|c| c.id != job.id).collect();
        if others.is_empty() {
            return col.child(shell::empty(
                "git-merge",
                "暂无其他节点",
                "请先在画布添加其他节点后再设置依赖关系。",
                cx,
            ));
        }
        for cand in others.into_iter() {
            let existing = job.needs.iter().find(|d| d.job_id == cand.id);
            let checked = existing.is_some();
            let cur_trig = existing
                .map(|d| d.trigger)
                .unwrap_or(DependencyTrigger::OnSuccess);
            let creates_cycle = !checked
                && cicd_v2::would_create_cycle_with_stages(
                    &pipe.stages,
                    &pipe.jobs,
                    &cand.id,
                    &job.id,
                );
            let j_chk = jid.clone();
            let c_chk = cand.id.clone();
            let j_tr = jid.clone();
            let c_tr = cand.id.clone();
            col = col.child(
                v_flex()
                    .w_full()
                    .p_2()
                    .gap_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if checked {
                        t.primary.opacity(0.42)
                    } else {
                        t.border
                    })
                    .bg(if creates_cycle {
                        t.muted.opacity(0.28)
                    } else {
                        t.background
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Checkbox::new(SharedString::from(format!(
                                    "insp-dep-chk-{jid}-{}",
                                    cand.id
                                )))
                                .checked(checked)
                                .disabled(busy || creates_cycle)
                                .label(cand.name.clone())
                                .on_click(cx.listener(
                                    move |v, val: &bool, _, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                            && let Some(j) =
                                                p.jobs.iter_mut().find(|x| x.id == j_chk)
                                        {
                                            if *val {
                                                if !j.needs.iter().any(|d| d.job_id == c_chk) {
                                                    j.needs.push(JobDependency {
                                                        job_id: c_chk.clone(),
                                                        trigger: DependencyTrigger::OnSuccess,
                                                    });
                                                }
                                            } else {
                                                j.needs.retain(|d| d.job_id != c_chk);
                                            }
                                        }
                                        v.persist_cicd_config_v2("已更新节点依赖关系", cx);
                                    },
                                )),
                            )
                            .child(div().flex_1())
                            .when(creates_cycle, |r| {
                                r.child(shell::badge("会成环", shell::Tone::Danger, cx))
                            })
                            .when(!creates_cycle, |r| {
                                r.child(
                                    div()
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .text_color(t.muted_foreground)
                                        .child(cand.id.clone()),
                                )
                            }),
                    )
                    .when(checked, |c| {
                        let trigs = [
                            DependencyTrigger::OnSuccess,
                            DependencyTrigger::Always,
                            DependencyTrigger::OnFailure,
                        ];
                        let trig_labels = [
                            DependencyTrigger::OnSuccess.label(),
                            DependencyTrigger::Always.label(),
                            DependencyTrigger::OnFailure.label(),
                        ];
                        let trig_idx = trigs.iter().position(|&x| x == cur_trig).unwrap_or(0);
                        let owner_tr = cx.weak_entity();
                        let jt = j_tr.clone();
                        let ct = c_tr.clone();
                        let seg_id = SharedString::from(format!("insp-dep-tr-{jid}-{}", cand.id));
                        c.child(
                            shell::segmented_bar(
                                seg_id,
                                &trig_labels,
                                trig_idx,
                                move |ix, _, cx| {
                                    let Some(&trig) = trigs.get(ix) else { return };
                                    let j_i = jt.clone();
                                    let c_i = ct.clone();
                                    let _ = owner_tr.update(cx, |v, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                            && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_i)
                                            && let Some(d) =
                                                j.needs.iter_mut().find(|x| x.job_id == c_i)
                                        {
                                            d.trigger = trig;
                                        }
                                        v.persist_cicd_config_v2("已更新依赖触发条件", cx);
                                    });
                                },
                            )
                            .disabled(busy),
                        )
                    }),
            );
        }
        col
    }

    /// Tab 3：具名产物导出声明与表达式变量参考。
    fn render_job_tab_artifacts(&self, job: &JobSpec, busy: bool, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let jid = job.id.clone();
        let jid_add = jid.clone();
        let mut col = v_flex().w_full().gap_3();
        col = col.child(
            v_flex()
                .p_2p5()
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .child(
                    h_flex()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("具名产物声明 ({})", job.artifacts.len())),
                        )
                        .child(
                            Button::new("insp-add-artifact")
                                .xsmall()
                                .primary()
                                .icon(shell::icon("plus").size(px(11.)))
                                .label("添加")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_add_artifact_dialog(jid_add.clone(), w, cx);
                                })),
                        ),
                )
                .when(job.artifacts.is_empty(), |c| {
                    c.child(
                        div()
                            .text_size(ts.caption)
                            .text_color(t.muted_foreground)
                            .child("暂无显式声明（ArchivePack / ArtifactVerify 步骤仍会自动导出产物）。"),
                    )
                })
                .children(job.artifacts.iter().map(|art| {
                    let j_rm = jid.clone();
                    let rm_name = art.name.clone();
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(6.))
                        .bg(t.muted.opacity(0.24))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(art.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .text_color(t.muted_foreground)
                                        .truncate()
                                        .child(art.path.clone()),
                                ),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "insp-rm-art-{jid}-{}",
                                art.name
                            )))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("trash").size(px(11.)))
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(o) = &mut v.ops
                                        && let Some(p) = o.cicd.active_pipeline_mut()
                                        && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_rm)
                                    {
                                        j.artifacts.retain(|a| a.name != rm_name);
                                    }
                                    v.persist_cicd_config_v2("已移除产物声明", cx);
                                })),
                        )
                })),
        );
        col.child(
            v_flex()
                .p_2p5()
                .gap_1()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.14))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("可用表达式变量"),
                )
                .children(
                    [
                        "${{ env.vars.<KEY> }}",
                        "${{ secrets.<KEY> }}",
                        "${{ connections.<id>.<field> }}",
                        "${{ steps.<id>.outputs.<key> }}",
                        "${{ jobs.<id>.artifacts.<name>.path }}",
                        "${{ version.name }} / ${{ version.code }}",
                    ]
                    .into_iter()
                    .map(|expr| {
                        div()
                            .text_size(ts.micro)
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .child(expr)
                    }),
                ),
        )
    }

    /// 弹窗：新建流水线。
    pub(in crate::preview::ops::cicd) fn open_create_pipeline_dialog(
        &self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 release-mobile"));
        let name_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 移动端热更新流水线"));
        let desc_in = cx.new(|cx| InputState::new(w, cx).placeholder("可选用途说明"));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (i_i, n_i, d_i) = (id_in.clone(), name_in.clone(), desc_in.clone());
            let o = owner.clone();
            dialog
                .title("新建流水线")
                .description("创建一条全新的独立 DAG 流水线，创建后可从画布左上角添加节点。")
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(dialog_field("流水线 ID", &id_in))
                        .child(dialog_field("显示名称", &name_in))
                        .child(dialog_field("说明（可选）", &desc_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("new-pipe-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("new-pipe-ok")
                                .small()
                                .primary()
                                .label("创建")
                                .on_click(move |_, w, cx| {
                                    let raw_id = i_i.read(cx).value().trim().to_owned();
                                    let name = n_i.read(cx).value().trim().to_owned();
                                    let desc = non_empty_opt(&d_i.read(cx).value());
                                    if raw_id.is_empty() || name.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            let base: String = raw_id
                                                .chars()
                                                .map(|c| {
                                                    if c.is_ascii_alphanumeric()
                                                        || matches!(c, '-' | '_')
                                                    {
                                                        c.to_ascii_lowercase()
                                                    } else {
                                                        '-'
                                                    }
                                                })
                                                .collect();
                                            let mut id = base.trim_matches('-').to_owned();
                                            if id.is_empty() {
                                                id = "pipeline".into();
                                            }
                                            if ops
                                                .cicd
                                                .config_v2
                                                .pipelines
                                                .iter()
                                                .any(|p| p.id == id)
                                            {
                                                let orig = id.clone();
                                                for n in 2..999 {
                                                    let cand = format!("{orig}-{n}");
                                                    if !ops
                                                        .cicd
                                                        .config_v2
                                                        .pipelines
                                                        .iter()
                                                        .any(|p| p.id == cand)
                                                    {
                                                        id = cand;
                                                        break;
                                                    }
                                                }
                                            }
                                            ops.cicd.config_v2.pipelines.push(PipelineSpec {
                                                id: id.clone(),
                                                name,
                                                description: desc,
                                                fail_fast: ops.cicd.config_v2.runner.fail_fast,
                                                inputs: Vec::new(),
                                                lanes: Vec::new(),
                                                stages: cicd_v2::default_matrix_stages(),
                                                jobs: Vec::new(),
                                            });
                                            ops.cicd.config_v2.active_pipeline_id = Some(id);
                                            ops.cicd.selected_job_id = None;
                                            ops.cicd.selected_edge = None;
                                            ops.cicd.studio_pan = (0.0, 0.0);
                                        }
                                        v.persist_cicd_config_v2("已新建流水线", cx);
                                    });
                                }),
                        ),
                )
        });
    }
}
