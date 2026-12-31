//! CI/CD「战情」监控视图：实时 DAG 节点波次态势卡片 + 可拖拽分栏 + 左侧 Step 时间轴 + 右侧流式日志实体。
//! 全部运行日志与步骤诊断均集中于本视图承载。

use super::*;

/// 将 `JobStatus` 映射为语义徽章色调。
pub(super) fn job_status_tone(status: JobStatus) -> shell::Tone {
    match status {
        JobStatus::Pending => shell::Tone::Neutral,
        JobStatus::Running => shell::Tone::Primary,
        JobStatus::WaitingApproval | JobStatus::Skipped | JobStatus::Cancelled => {
            shell::Tone::Warning
        }
        JobStatus::Passed => shell::Tone::Success,
        JobStatus::Failed => shell::Tone::Danger,
    }
}

/// 将领域层 `StepBadgeTone` 映射为桌面外壳色调。
fn step_badge_tone_to_shell(tone: StepBadgeTone) -> shell::Tone {
    match tone {
        StepBadgeTone::Success => shell::Tone::Success,
        StepBadgeTone::Danger => shell::Tone::Danger,
        StepBadgeTone::Warning => shell::Tone::Warning,
        StepBadgeTone::Neutral => shell::Tone::Neutral,
    }
}

/// 将 `StepStatus` 映射为语义徽章色调。
fn step_status_tone(status: StepStatus) -> shell::Tone {
    match status {
        StepStatus::Pending => shell::Tone::Neutral,
        StepStatus::Running => shell::Tone::Primary,
        StepStatus::Passed => shell::Tone::Success,
        StepStatus::Failed => shell::Tone::Danger,
        StepStatus::Skipped | StepStatus::Cancelled => shell::Tone::Warning,
    }
}

/// 将毫秒耗时格式化为紧凑文本。
fn fmt_elapsed(ms: u64) -> String {
    if ms == 0 {
        "—".into()
    } else if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

impl WorkspacePreview {
    /// 渲染「战情」视图主体（状态条 + 实时 DAG 卡片 + 可拖拽分栏 + Step 时间轴 + 隔离日志面板）。
    pub(super) fn render_cicd_war_room(
        &self,
        ops: &Ops,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &ops.cicd;
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let log_maximized = state.log_view.read(cx).is_maximized();
        let summary_h = state.summary_height.unwrap_or(210.0).clamp(110.0, 560.0);
        let has_clearable = !state.live_jobs.is_empty() || state.active_run_v2.is_some();

        // 计算可续跑的失败/跳过/中止节点集合
        let resume_info = if !busy {
            state
                .active_run_v2
                .as_ref()
                .filter(|r| {
                    r.jobs.iter().any(|j| {
                        matches!(
                            j.status,
                            JobStatus::Failed | JobStatus::Cancelled | JobStatus::Skipped
                        )
                    })
                })
                .and_then(|run| {
                    let pipe = state.active_pipeline()?;
                    let set =
                        cicd_v2::compute_resume_set_with_stages(&pipe.stages, &pipe.jobs, run);
                    (!set.is_empty()).then(|| (run.clone(), set))
                })
        } else {
            None
        };

        // 顶部精简状态与快捷动作条
        let status_strip = h_flex()
            .flex_shrink_0()
            .h(px(38.))
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(t.border)
            .bg(t.muted.opacity(0.16))
            .child(
                if busy {
                    shell::badge("执行中", shell::Tone::Primary, cx)
                } else if let Some(ref run) = state.active_run_v2 {
                    let warnings = run
                        .jobs
                        .iter()
                        .flat_map(|j| &j.steps)
                        .map(StepRunRecord::warning_count)
                        .sum::<usize>();
                    if run.passed && warnings>0 {
                        shell::badge(format!("通过 · {warnings} 条告警"),shell::Tone::Warning,cx)
                    } else if run.passed {
                        shell::badge("已通过", shell::Tone::Success, cx)
                    } else if run.cancelled {
                        shell::badge("已中止", shell::Tone::Warning, cx)
                    } else {
                        shell::badge("存在失败", shell::Tone::Danger, cx)
                    }
                } else {
                    shell::badge("待命", shell::Tone::Neutral, cx)
                },
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child(if let Some(ref run) = state.active_run_v2 {
                        format!(
                            "{} · {} · {} · {}",
                            run.pipeline_name, run.env_name, run.mode_label, run.started_at
                        )
                    } else if busy {
                        "正在并发调度 DAG 流水线，点击下方节点或步骤即可联动查看日志…".into()
                    } else {
                        "尚无本次运行记录；可在顶部触发「预演 / 仅构建 / 构建并发布」，或从「历史」回看。".into()
                    }),
            )
            .when_some(resume_info, |row, (prior_run, resume_set)| {
                let cnt = resume_set.len();
                let mode = match prior_run.mode_key.as_str() {
                    "dry_run" => CicdRunMode::DryRun,
                    "build_only" => CicdRunMode::BuildOnly,
                    "deploy_only" => CicdRunMode::DeployOnly,
                    _ => CicdRunMode::BuildAndDeploy,
                };
                let mut row=row;
                if prior_run.passed && prior_run.mode_key=="build_only" && prior_run.successful_jobs().any(|j|!j.artifacts.is_empty() && j.artifacts.iter().all(|a|a.sha256.is_some())) {
                    let previous=prior_run.clone();
                    let selected=resume_set.clone();
                    row=row.child(Button::new("war-release-artifact").xsmall().outline()
                        .label("仅发布历史制品").tooltip("核对当前环境、制品摘要、未执行的发布节点和版本风险。不会重新构建")
                        .on_click(cx.listener(move|v,_,w,cx|{
                            v.confirm_cicd_run_v2(CicdRunMode::DeployOnly,Some(selected.clone()),Some(previous.clone()),w,cx);
                        })));
                }
                row.child(
                    Button::new("war-resume-btn")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("rotate-ccw").size(px(11.)))
                        .label(format!("恢复计划 ({cnt})"))
                        .tooltip("查看复用结果、局部恢复与风险，确认前不执行")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.confirm_cicd_run_v2(
                                mode,
                                Some(resume_set.clone()),
                                Some(prior_run.clone()),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .when(!busy && has_clearable, |row| {
                row.child(
                    Button::new("war-clear-status")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("eraser").size(px(11.)))
                        .label("清除状态")
                        .on_click(cx.listener(|v, _, _, cx| v.clear_cicd_status(cx))),
                )
            })
            .child(
                Button::new("war-history")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("clock").size(px(11.)))
                    .label(format!("历史 ({})", state.runs_v2.len()))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(WorkspaceEvent::OpenRightDrawer(
                            spatial::DrawerKind::CicdHistory,
                        ));
                    })),
            )
            .when(state.current_env_preview().is_some(), |row| {
                row.child(
                    Button::new("war-remote-ops")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("globe").size(px(11.)))
                        .label("服务器运维台")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::OpenRightDrawer(
                                spatial::DrawerKind::RemoteOps,
                            ));
                        })),
                )
            });

        // 确定当前聚焦的节点（优先显式选中 → 首个失败 → 首个运行中 → 首个）
        let selected_job: Option<&JobRunRecord> = state
            .war_selected_job_id
            .as_deref()
            .and_then(|id| state.live_jobs.iter().find(|j| j.id == id))
            .or_else(|| {
                state
                    .live_jobs
                    .iter()
                    .find(|j| j.status == JobStatus::Failed)
            })
            .or_else(|| {
                state
                    .live_jobs
                    .iter()
                    .find(|j| j.status == JobStatus::Running)
            })
            .or_else(|| state.live_jobs.first());
        let selected_job_id = selected_job.map(|j| j.id.clone());

        // 优先按方案 C 阶段列展示战情态势（隐藏本次未参与的空列）；无 stages 时回退运行子图波次。
        let wave_groups: Vec<(String, Option<bool>, Vec<&JobRunRecord>)> = if let Some(pipe) =
            state.active_pipeline()
            && !state.live_jobs.is_empty()
        {
            if !pipe.stages.is_empty() {
                let cols = cicd_v2::ordered_stages(&pipe.stages);
                let mut placed: BTreeSet<&str> = BTreeSet::new();
                let mut groups = Vec::new();
                for col in &cols {
                    let mut cards = Vec::new();
                    for jdef in pipe
                        .jobs
                        .iter()
                        .filter(|j| j.stage_id.as_deref() == Some(col.id.as_str()))
                    {
                        if let Some(jr) = state.live_jobs.iter().find(|r| r.id == jdef.id) {
                            placed.insert(jr.id.as_str());
                            cards.push(jr);
                        }
                    }
                    if !cards.is_empty() {
                        groups.push((col.name.clone(), Some(col.barrier), cards));
                    }
                }
                let rest: Vec<&JobRunRecord> = state
                    .live_jobs
                    .iter()
                    .filter(|r| !placed.contains(r.id.as_str()))
                    .collect();
                if !rest.is_empty() {
                    groups.push(("其他节点".into(), None, rest));
                }
                groups
            } else {
                let live_ids: BTreeSet<String> =
                    state.live_jobs.iter().map(|r| r.id.clone()).collect();
                let (pruned, _) = cicd_v2::prune_subgraph(&pipe.jobs, &live_ids);
                if let Ok(analysis) = cicd_v2::validate_dag(&pruned)
                    && !analysis.waves.is_empty()
                {
                    let mut placed: BTreeSet<&str> = BTreeSet::new();
                    let mut groups = Vec::new();
                    for (wi, wave) in analysis.waves.iter().enumerate() {
                        let mut cards = Vec::new();
                        for jid in wave {
                            if let Some(jr) = state.live_jobs.iter().find(|r| &r.id == jid) {
                                placed.insert(jr.id.as_str());
                                cards.push(jr);
                            }
                        }
                        if !cards.is_empty() {
                            groups.push((format!("第 {} 波", wi + 1), None, cards));
                        }
                    }
                    let rest: Vec<&JobRunRecord> = state
                        .live_jobs
                        .iter()
                        .filter(|r| !placed.contains(r.id.as_str()))
                        .collect();
                    if !rest.is_empty() {
                        groups.push((format!("第 {} 波", groups.len() + 1), None, rest));
                    }
                    groups
                } else {
                    vec![("第 1 波".into(), None, state.live_jobs.iter().collect())]
                }
            }
        } else if !state.live_jobs.is_empty() {
            vec![("第 1 波".into(), None, state.live_jobs.iter().collect())]
        } else {
            Vec::new()
        };

        let mut root = v_flex().flex_1().w_full().min_h_0().overflow_hidden();
        root = root.child(status_strip);

        if !log_maximized {
            let dag_strip: AnyElement = if state.live_jobs.is_empty() {
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(shell::empty(
                        "activity",
                        "等待执行态势",
                        "切换至「编排」检查 DAG 与参数，或点击右上角触发运行。",
                        cx,
                    ))
                    .into_any_element()
            } else {
                h_flex()
                    .id("war-dag-waves")
                    .size_full()
                    .p_3()
                    .gap_3()
                    .items_start()
                    .overflow_x_scroll()
                    .overflow_y_scroll()
                    .children(
                        wave_groups
                            .into_iter()
                            .map(|(col_title, barrier_opt, cards)| {
                                v_flex()
                                    .flex_shrink_0()
                                    .w(px(236.))
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(ts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .font_features(shell::tabular_figures())
                                                    .text_color(t.muted_foreground)
                                                    .child(col_title),
                                            )
                                            .when_some(barrier_opt, |r, is_bar| {
                                                r.child(shell::badge(
                                                    if is_bar { "栅栏" } else { "流式" },
                                                    if is_bar {
                                                        shell::Tone::Warning
                                                    } else {
                                                        shell::Tone::Neutral
                                                    },
                                                    cx,
                                                ))
                                            }),
                                    )
                                    .children(cards.into_iter().map(|jr| {
                                        let is_sel =
                                            selected_job_id.as_deref() == Some(jr.id.as_str());
                                        let is_run = jr.status == JobStatus::Running;
                                        let is_fail = jr.status == JobStatus::Failed;
                                        let passed_steps = jr
                                            .steps
                                            .iter()
                                            .filter(|s| s.status == StepStatus::Passed)
                                            .count();
                                        let total_steps = jr.steps.len();
                                        let art_size =
                                            jr.artifacts.first().map(|a| format_bytes(a.bytes));
                                        let jid_click = jr.id.clone();
                                        let jid_card = jr.id.clone();
                                        let jname_click = jr.name.clone();
                                        let focus_log = jr
                                            .failed_step_id
                                            .as_deref()
                                            .and_then(|fsid| {
                                                jr.steps.iter().find(|s| s.id == fsid).and_then(
                                                    |s| {
                                                        s.log_path.clone().map(|p| {
                                                            (format!("{} · {}", jr.name, s.name), p)
                                                        })
                                                    },
                                                )
                                            })
                                            .or_else(|| {
                                                jr.log_path
                                                    .clone()
                                                    .map(|p| (jname_click.clone(), p))
                                            });
                                        v_flex()
                                            .id(SharedString::from(format!("war-job-{jid_card}")))
                                            .w_full()
                                            .p_2()
                                            .gap_1()
                                            .rounded(px(8.))
                                            .border_1()
                                            .border_color(if is_fail && is_sel {
                                                t.danger
                                            } else if is_sel {
                                                t.primary
                                            } else if is_fail {
                                                t.danger.opacity(0.45)
                                            } else {
                                                t.border
                                            })
                                            .bg(if is_sel {
                                                t.background
                                            } else if is_fail {
                                                t.danger.opacity(0.05)
                                            } else {
                                                t.popover
                                            })
                                            .cursor_pointer()
                                            .hover(|s| s.border_color(t.primary.opacity(0.55)))
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.war_selected_job_id =
                                                        Some(jid_click.clone());
                                                    o.cicd.war_selected_step_id = None;
                                                    let lv = o.cicd.log_view.clone();
                                                    if let Some((lbl, path)) = focus_log.clone() {
                                                        lv.update(cx, |log, cx| {
                                                            log.focus_file_log(lbl, path, cx);
                                                        });
                                                    } else {
                                                        lv.update(cx, |log, cx| {
                                                            log.focus_summary(cx)
                                                        });
                                                    }
                                                    cx.notify();
                                                }
                                            }))
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(if is_run {
                                                        shell::pulse_dot(
                                                            SharedString::from(format!(
                                                                "war-jdot-{jid_card}"
                                                            )),
                                                            t.primary,
                                                        )
                                                    } else {
                                                        div()
                                                            .size(px(6.))
                                                            .flex_shrink_0()
                                                            .rounded_full()
                                                            .bg(match jr.status {
                                                                JobStatus::Passed => t.success,
                                                                JobStatus::Failed => t.danger,
                                                                JobStatus::Skipped
                                                                | JobStatus::Cancelled
                                                                | JobStatus::WaitingApproval => {
                                                                    t.warning
                                                                }
                                                                _ => {
                                                                    t.muted_foreground.opacity(0.45)
                                                                }
                                                            })
                                                            .into_any_element()
                                                    })
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child(jr.name.clone()),
                                                    )
                                                    .child(shell::badge(
                                                        if jr.status == JobStatus::Passed
                                                            && jr
                                                                .steps
                                                                .iter()
                                                                .any(|s| s.warning_count() > 0)
                                                        {
                                                            "成功，有警告"
                                                        } else {
                                                            jr.status.label()
                                                        },
                                                        if jr.status == JobStatus::Passed
                                                            && jr
                                                                .steps
                                                                .iter()
                                                                .any(|s| s.warning_count() > 0)
                                                        {
                                                            shell::Tone::Warning
                                                        } else {
                                                            job_status_tone(jr.status)
                                                        },
                                                        cx,
                                                    )),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(ts.micro)
                                                            .font_family(t.mono_font_family.clone())
                                                            .text_color(t.muted_foreground)
                                                            .child(if !jr.branch.is_empty() {
                                                                jr.branch.clone()
                                                            } else if !jr.source_label.is_empty() {
                                                                jr.source_label.clone()
                                                            } else {
                                                                jr.id.clone()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(ts.micro)
                                                            .font_family(t.mono_font_family.clone())
                                                            .font_features(shell::tabular_figures())
                                                            .text_color(t.muted_foreground)
                                                            .child(fmt_elapsed(jr.elapsed_ms)),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(shell::badge(
                                                        format!("{passed_steps}/{total_steps} 步"),
                                                        shell::Tone::Neutral,
                                                        cx,
                                                    ))
                                                    .when_some(art_size, |r, sz| {
                                                        r.child(shell::badge(
                                                            sz,
                                                            shell::Tone::Success,
                                                            cx,
                                                        ))
                                                    })
                                                    .when(jr.cache_hit, |r| {
                                                        r.child(shell::badge(
                                                            "缓存命中",
                                                            shell::Tone::Primary,
                                                            cx,
                                                        ))
                                                    }),
                                            )
                                            .when_some(jr.error.as_ref(), |c, err| {
                                                c.child(
                                                    div()
                                                        .w_full()
                                                        .truncate()
                                                        .text_size(ts.caption)
                                                        .text_color(t.danger)
                                                        .child(err.clone()),
                                                )
                                            })
                                    }))
                            }),
                    )
                    .into_any_element()
            };

            root = root.child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(summary_h))
                    .bg(t.muted.opacity(0.06))
                    .child(dag_strip),
            );

            // 可拖拽垂直分割条
            let cur_h = summary_h;
            root = root.child(
                div()
                    .id("war-log-splitter")
                    .flex_shrink_0()
                    .w_full()
                    .h(px(6.))
                    .cursor_row_resize()
                    .border_y_1()
                    .border_color(t.border.opacity(0.75))
                    .bg(t.muted.opacity(0.28))
                    .hover(|s| s.bg(t.primary.opacity(0.25)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.dragging_log_split = Some((ev.position.y.as_f32(), cur_h));
                                cx.notify();
                            }
                        }),
                    ),
            );
        }

        // 下半区：左侧 Step 时间轴 + 右侧隔离流式日志实体
        let mut bottom = h_flex().flex_1().w_full().min_h_0().overflow_hidden();
        if let Some(job) = selected_job {
            let job_name_hdr = job.name.clone();
            let sel_step_id = state.war_selected_step_id.as_deref();
            let steps_panel = v_flex()
                .w(px(292.))
                .h_full()
                .flex_shrink_0()
                .border_r_1()
                .border_color(t.border)
                .bg(shell::pane_bg(cx))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .h(px(36.))
                        .px_3()
                        .gap_1p5()
                        .items_center()
                        .border_b_1()
                        .border_color(t.border.opacity(0.75))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("步骤时间轴 · {job_name_hdr}")),
                        )
                        .child(
                            Button::new("war-focus-summary")
                                .xsmall()
                                .ghost()
                                .label("总日志")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(o) = &mut v.ops {
                                        o.cicd.war_selected_step_id = None;
                                        let lv = o.cicd.log_view.clone();
                                        lv.update(cx, |log, cx| log.focus_summary(cx));
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .child(
                    v_flex()
                        .id("war-steps-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .p_2()
                        .gap_1p5()
                        .when(job.steps.is_empty(), |c| {
                            c.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child("该节点尚无步骤记录。"),
                            )
                        })
                        .children(job.steps.iter().enumerate().map(|(si, st)| {
                            let is_sel = sel_step_id == Some(st.id.as_str());
                            let sid_click = st.id.clone();
                            let log_focus = st
                                .log_path
                                .clone()
                                .map(|p| (format!("{job_name_hdr} · {}", st.name), p));
                            v_flex()
                                .id(SharedString::from(format!("war-step-{}-{}", job.id, st.id)))
                                .w_full()
                                .min_w_0()
                                .flex_shrink_0()
                                .p_2()
                                .gap_1()
                                .rounded(px(7.))
                                .border_1()
                                .border_color(if st.status == StepStatus::Failed {
                                    t.danger.opacity(if is_sel { 0.8 } else { 0.42 })
                                } else if is_sel {
                                    t.primary.opacity(0.65)
                                } else {
                                    t.border.opacity(0.75)
                                })
                                .bg(if is_sel {
                                    t.primary.opacity(0.08)
                                } else if st.status == StepStatus::Failed {
                                    t.danger.opacity(0.05)
                                } else {
                                    t.background
                                })
                                .cursor_pointer()
                                .hover(|s| s.border_color(t.primary.opacity(0.5)))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(o) = &mut v.ops {
                                        o.cicd.war_selected_step_id = Some(sid_click.clone());
                                        if let Some((lbl, path)) = log_focus.clone() {
                                            let lv = o.cicd.log_view.clone();
                                            lv.update(cx, |log, cx| {
                                                log.focus_file_log(lbl, path, cx);
                                            });
                                        }
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .font_features(shell::tabular_figures())
                                                .child(format!("#{} {}", si + 1, st.name)),
                                        )
                                        .child(shell::badge(
                                            st.status.label(),
                                            step_status_tone(st.status),
                                            cx,
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(ts.micro)
                                                .text_color(t.muted_foreground)
                                                .child(st.kind_label.clone()),
                                        )
                                        .children(st.code_badges().into_iter().map(|b| {
                                            shell::badge(
                                                b.label,
                                                step_badge_tone_to_shell(b.tone),
                                                cx,
                                            )
                                        }))
                                        .when_some(
                                            st.http.as_ref().filter(|h| {
                                                h.total_warnings.max(h.warnings.len()) > 0
                                            }),
                                            |r, h| {
                                                r.child(shell::badge(
                                                    format!(
                                                        "{} 条告警",
                                                        h.total_warnings.max(h.warnings.len())
                                                    ),
                                                    shell::Tone::Warning,
                                                    cx,
                                                ))
                                            },
                                        )
                                        .when_some(
                                            st.http.as_ref().filter(|h| h.assertions_total > 0),
                                            |r, h| {
                                                if !h.business_failed
                                                    && st.status == StepStatus::Failed
                                                    && h.assertions_passed == 0
                                                {
                                                    r.child(shell::badge(
                                                        "断言未执行",
                                                        shell::Tone::Neutral,
                                                        cx,
                                                    ))
                                                } else {
                                                    let tone = if h.assertions_passed
                                                        == h.assertions_total
                                                    {
                                                        shell::Tone::Success
                                                    } else if h.business_failed
                                                        || st.status == StepStatus::Failed
                                                    {
                                                        shell::Tone::Danger
                                                    } else {
                                                        shell::Tone::Neutral
                                                    };
                                                    r.child(shell::badge(
                                                        format!(
                                                            "断言 {}/{}",
                                                            h.assertions_passed, h.assertions_total
                                                        ),
                                                        tone,
                                                        cx,
                                                    ))
                                                }
                                            },
                                        )
                                        .child(div().flex_1())
                                        .child(
                                            div()
                                                .text_size(ts.micro)
                                                .font_family(t.mono_font_family.clone())
                                                .font_features(shell::tabular_figures())
                                                .text_color(t.muted_foreground)
                                                .child(fmt_elapsed(st.elapsed_ms)),
                                        ),
                                )
                                .when(!st.outputs_public.is_empty(), |c| {
                                    let is_http = st.is_http_request();
                                    c.child(h_flex().gap_1().flex_wrap().children(
                                        st.outputs_public.iter().take(4).map(|(k, val)| {
                                            let shown = if is_http {
                                                safe_output_badge_value(k, val)
                                            } else {
                                                truncate_chars(val, 18)
                                            };
                                            shell::badge(
                                                format!("{k}={shown}"),
                                                shell::Tone::Neutral,
                                                cx,
                                            )
                                        }),
                                    ))
                                })
                                .when_some(
                                    st.http.as_ref().filter(|h| {
                                        !h.warnings.is_empty()
                                            || h.total_warnings > h.warnings.len()
                                    }),
                                    |c, h| {
                                        let omitted =
                                            h.total_warnings.saturating_sub(h.warnings.len());
                                        c.child(
                                            v_flex()
                                                .gap_0p5()
                                                .children(h.warnings.iter().map(|line| {
                                                    div()
                                                        .text_size(ts.caption)
                                                        .text_color(t.warning)
                                                        .whitespace_normal()
                                                        .child(format!("告警：{line}"))
                                                }))
                                                .when(omitted > 0, |col| {
                                                    col.child(
                                                        div()
                                                            .text_size(ts.caption)
                                                            .text_color(t.warning)
                                                            .whitespace_normal()
                                                            .child(format!(
                                                                "另有 {omitted} 条告警已折叠"
                                                            )),
                                                    )
                                                }),
                                        )
                                    },
                                )
                                .when_some(st.delivery.as_ref(), |c, r| {
                                    let mut detail = v_flex()
                                        .gap_1()
                                        .child(shell::badge(
                                            r.label(),
                                            if !r.allows_downstream() {
                                                shell::Tone::Danger
                                            } else if !r.warnings.is_empty() {
                                                shell::Tone::Warning
                                            } else {
                                                shell::Tone::Success
                                            },
                                            cx,
                                        ))
                                        .child(div().text_xs().whitespace_normal().child(format!(
                                            "{} · {} · 主码 {:?} · SSH {:?} · {}",
                                            r.target,
                                            r.mode,
                                            r.main_code,
                                            r.transport_code,
                                            if r.health_required {
                                                "已配置独立健康检查"
                                            } else {
                                                "未配置独立健康检查"
                                            }
                                        )));
                                    if let Some(ref source) = r.artifact_sha256 {
                                        let state = match &r.remote_sha256 {
                                            Some(hash) if hash == source => "远端暂存摘要一致",
                                            Some(_) => "远端暂存摘要不一致",
                                            None => "远端暂存摘要未核验",
                                        };
                                        detail = detail.child(
                                            div()
                                                .text_xs()
                                                .whitespace_normal()
                                                .child(format!("{state} · SHA-256 {source}")),
                                        );
                                    }
                                    for p in &r.phases {
                                        detail = detail.child(
                                            div()
                                                .text_xs()
                                                .text_color(match p.code {
                                                    Some(0) => t.foreground,
                                                    Some(_)
                                                        if p.name.starts_with("cleanup")
                                                            || p.name == "unlock" =>
                                                    {
                                                        t.warning
                                                    }
                                                    _ => t.danger,
                                                })
                                                .whitespace_normal()
                                                .child(format!(
                                                    "{} · {} · {} · {}",
                                                    p.name,
                                                    p.identity,
                                                    fmt_elapsed(p.elapsed_ms),
                                                    p.code.map_or_else(
                                                        || "待核验".into(),
                                                        |c| format!("退出码 {c}")
                                                    )
                                                )),
                                        );
                                    }
                                    for line in r.progress.iter().chain(&r.warnings) {
                                        detail = detail.child(
                                            div().text_xs().whitespace_normal().child(line.clone()),
                                        );
                                    }
                                    c.child(detail)
                                })
                                .when_some(st.error.as_ref(), |c, err| {
                                    c.child(
                                        div()
                                            .text_size(ts.caption)
                                            .text_color(t.danger)
                                            .whitespace_normal()
                                            .child(err.clone()),
                                    )
                                })
                        })),
                );
            bottom = bottom.child(steps_panel);
        }

        bottom = bottom.child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(state.log_view.clone()),
        );

        root.child(bottom).into_any_element()
    }
}
