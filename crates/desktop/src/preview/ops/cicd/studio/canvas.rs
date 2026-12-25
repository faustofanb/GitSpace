//! DAG 可视化编排画布：点阵网格背景、平滑三次贝塞尔依赖曲线与箭头、
//! 节点自由拖拽定位、右→左输出/输入端口实时拉线连线（即时防环）与工具栏。

use super::*;

impl WorkspacePreview {
    /// 渲染 DAG 编排画布区（含紧凑画布工具栏、底层矢量连线 `canvas` 与上层绝对定位节点卡片）。
    pub(super) fn render_dag_canvas(
        &self,
        ops: &Ops,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &ops.cicd;
        let busy = state.running;
        let zoom = state.studio_zoom.clamp(0.65, 1.5);
        let pan = state.studio_pan;
        let pipe = state.active_pipeline();
        let jobs = pipe.map(|p| p.jobs.clone()).unwrap_or_default();
        let raw_stages = pipe.map(|p| p.stages.clone()).unwrap_or_default();
        let stages = cicd_v2::ordered_stages(&raw_stages);
        let has_stages = !stages.is_empty();
        let dag_validation = cicd_v2::validate_pipeline_dag(&raw_stages, &jobs);
        let dag_ok = dag_validation.is_ok();
        let (dag_badge_label, dag_tooltip) = match &dag_validation {
            Ok(a) if has_stages => (
                format!("{} 阶段 · {} 波", stages.len(), a.waves.len()),
                format!(
                    "DAG 校验通过：{} 个阶段列，共 {} 个拓扑波次",
                    stages.len(),
                    a.waves.len()
                ),
            ),
            Ok(a) => (
                format!("{} 波", a.waves.len()),
                format!("DAG 校验通过：共 {} 个拓扑波次", a.waves.len()),
            ),
            Err(e) => (
                "DAG 异常".to_owned(),
                format!("DAG 校验失败：{}", e.message),
            ),
        };

        let canvas_toolbar =
            self.render_studio_toolbar(ops, dag_ok, dag_badge_label, dag_tooltip, cx);
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);

        // 预先提取坐标表与选中节点上下游高亮集合。
        let mut pos_map: BTreeMap<String, (f32, f32)> = BTreeMap::new();
        for (idx, job) in jobs.iter().enumerate() {
            pos_map.insert(job.id.clone(), effective_node_pos(job, idx));
        }
        let selected_id = state.selected_job_id.as_deref();
        let mut upstream_ids: BTreeSet<String> = BTreeSet::new();
        let mut downstream_ids: BTreeSet<String> = BTreeSet::new();
        if let Some(sel) = selected_id {
            for j in &jobs {
                if j.id == sel {
                    for dep in &j.needs {
                        upstream_ids.insert(dep.job_id.clone());
                    }
                } else if j.needs.iter().any(|d| d.job_id == sel) {
                    downstream_ids.insert(j.id.clone());
                }
            }
        }

        type DagEdgeDraw = (
            String,
            String,
            (f32, f32),
            (f32, f32),
            DependencyTrigger,
            bool,
        );
        let mut edges_draw: Vec<DagEdgeDraw> = Vec::new();
        for job in &jobs {
            let Some(&to_pos) = pos_map.get(&job.id) else {
                continue;
            };
            for dep in &job.needs {
                if let Some(&from_pos) = pos_map.get(&dep.job_id) {
                    let is_sel = state
                        .selected_edge
                        .as_ref()
                        .is_some_and(|(f, to)| f == &dep.job_id && to == &job.id);
                    edges_draw.push((
                        dep.job_id.clone(),
                        job.id.clone(),
                        from_pos,
                        to_pos,
                        dep.trigger,
                        is_sel,
                    ));
                }
            }
        }
        let wire_draw = state.wiring_edge.clone().and_then(|w| {
            let from_pos = pos_map.get(&w.from_job_id).copied()?;
            Some((from_pos, w.cursor_canvas, w.would_cycle))
        });

        let origin_cell = state.canvas_origin.clone();
        let size_cell = state.canvas_size.clone();
        let dot_color = t.border.opacity(0.42);
        let lane_band_a = t.muted.opacity(0.14);
        let lane_band_b = t.muted.opacity(0.05);
        let barrier_line_c = t.warning.opacity(0.68);
        let edge_default = t.muted_foreground.opacity(0.55);
        let edge_dimmed = t.muted_foreground.opacity(0.24);
        let edge_selected = t.primary;
        let edge_related = t.info;
        let edge_fail = t.danger;
        let edge_always = t.warning;
        let has_sel_node = selected_id.is_some();
        let sel_node_owned = selected_id.map(str::to_owned);
        let edges_for_canvas = edges_draw.clone();

        // 计算阶段列垂直泳道背景带、同步栅栏线与列头标题胶囊。
        let mut stage_bands: Vec<(f32, f32, bool)> = Vec::new();
        let mut wave_headers = Vec::new();
        if has_stages {
            for (si, st) in stages.iter().enumerate() {
                let mut xs = Vec::new();
                let mut min_y = f32::MAX;
                let mut cnt = 0usize;
                for j in &jobs {
                    if j.stage_id.as_deref() == Some(st.id.as_str())
                        && let Some(&(x, y)) = pos_map.get(&j.id)
                    {
                        xs.push(x);
                        min_y = min_y.min(y);
                        cnt += 1;
                    }
                }
                let col_x = if xs.is_empty() {
                    48.0 + si as f32 * 316.0
                } else {
                    xs.iter().copied().fold(f32::MAX, f32::min)
                };
                let max_x = if xs.is_empty() {
                    col_x + NODE_W
                } else {
                    xs.iter().copied().fold(f32::MIN, f32::max) + NODE_W
                };
                let band_l = (col_x - 26.0) * zoom + pan.0;
                let band_w = (max_x - col_x + 52.0) * zoom;
                stage_bands.push((band_l, band_w, st.barrier));
                let hy = if min_y < f32::MAX {
                    (min_y - 34.0) * zoom + pan.1
                } else {
                    12.0
                };
                let accent = if st.barrier { t.warning } else { t.primary };
                wave_headers.push(
                    h_flex()
                        .id(SharedString::from(format!("studio-stage-hdr-{}", st.id)))
                        .absolute()
                        .left(px(col_x * zoom + pan.0))
                        .top(px(hy.max(8.0)))
                        .px_2()
                        .py(px(3.0))
                        .gap_1p5()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if st.barrier {
                            t.warning.opacity(0.55)
                        } else {
                            t.border.opacity(0.75)
                        })
                        .bg(t.popover.opacity(0.92))
                        .child(
                            div()
                                .size(px(16.))
                                .rounded_full()
                                .bg(accent.opacity(0.16))
                                .text_color(accent)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(ts.micro)
                                .font_weight(FontWeight::BOLD)
                                .font_features(shell::tabular_figures())
                                .child(format!("{}", si + 1)),
                        )
                        .child(
                            div()
                                .text_size(ts.micro)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.foreground)
                                .child(format!("{} · {cnt}", st.name)),
                        )
                        .when(si > 0, |r| {
                            r.child(shell::badge(
                                if st.barrier { "栅栏" } else { "流式" },
                                if st.barrier {
                                    shell::Tone::Warning
                                } else {
                                    shell::Tone::Neutral
                                },
                                cx,
                            ))
                        }),
                );
            }
        } else if let Ok(ref analysis) = dag_validation {
            for (wi, wave) in analysis.waves.iter().enumerate() {
                let mut sum_x = 0.0_f32;
                let mut min_y = f32::MAX;
                let mut cnt = 0usize;
                for jid in wave {
                    if let Some(&(x, y)) = pos_map.get(jid) {
                        sum_x += x;
                        min_y = min_y.min(y);
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    let avg_x = sum_x / cnt as f32;
                    let hx = avg_x * zoom + pan.0;
                    let hy = (min_y - 30.0) * zoom + pan.1;
                    wave_headers.push(
                        div()
                            .id(SharedString::from(format!("studio-wave-hdr-{wi}")))
                            .absolute()
                            .left(px(hx))
                            .top(px(hy.max(8.0)))
                            .px_2()
                            .py(px(2.5))
                            .rounded_full()
                            .border_1()
                            .border_color(t.border.opacity(0.65))
                            .bg(t.popover.opacity(0.9))
                            .text_size(ts.micro)
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_features(shell::tabular_figures())
                            .text_color(t.muted_foreground)
                            .child(format!("第 {} 波 · {cnt} 节点", wi + 1)),
                    );
                }
            }
        }
        let bands_for_canvas = stage_bands;

        // 底层 GPUI canvas：记录原点与视口尺寸、画阶段背景带与栅栏线、点阵背景、三次贝塞尔依赖连线与方向箭头
        let vector_layer = canvas(
            move |bounds, _, _| {
                origin_cell.set((bounds.origin.x.as_f32(), bounds.origin.y.as_f32()));
                size_cell.set((bounds.size.width.as_f32(), bounds.size.height.as_f32()));
            },
            move |bounds, _, w, _cx| {
                let bw = bounds.size.width.as_f32();
                let bh = bounds.size.height.as_f32();
                // 阶段列垂直背景带与同步栅栏竖线
                for (bi, &(band_l, band_w, is_barrier)) in bands_for_canvas.iter().enumerate() {
                    let fill_c = if bi % 2 == 0 {
                        lane_band_a
                    } else {
                        lane_band_b
                    };
                    w.paint_quad(fill(
                        Bounds::new(
                            point(bounds.origin.x + px(band_l), bounds.origin.y),
                            size(px(band_w.max(0.0)), px(bh)),
                        ),
                        fill_c,
                    ));
                    if is_barrier {
                        w.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(band_l), bounds.origin.y),
                                size(px(2.0), px(bh)),
                            ),
                            barrier_line_c,
                        ));
                    }
                }

                // 细线网格（以垂直/水平整线替代数千个点阵 `paint_quad`，显著降低 GPU 绘制调用）。
                let step = (24.0 * zoom).max(16.0);
                let line_color = dot_color.opacity(0.45);
                let ox = pan.0.rem_euclid(step);
                let oy = pan.1.rem_euclid(step);
                let mut gx = ox;
                while gx < bw {
                    w.paint_quad(fill(
                        Bounds::new(
                            point(bounds.origin.x + px(gx), bounds.origin.y),
                            size(px(1.0), px(bh)),
                        ),
                        line_color,
                    ));
                    gx += step;
                }
                let mut gy = oy;
                while gy < bh {
                    w.paint_quad(fill(
                        Bounds::new(
                            point(bounds.origin.x, bounds.origin.y + px(gy)),
                            size(px(bw), px(1.0)),
                        ),
                        line_color,
                    ));
                    gy += step;
                }

                // 已有 DAG 依赖曲线与终点箭头
                let draw_arrow =
                    |w: &mut Window, x0: f32, y0: f32, x1: f32, y1: f32, col: Hsla, width: f32| {
                        let ctrl = ((x1 - x0).abs() * 0.45).max(48.0 * zoom);
                        let p0 = point(bounds.origin.x + px(x0), bounds.origin.y + px(y0));
                        let p1 = point(bounds.origin.x + px(x1), bounds.origin.y + px(y1));
                        let c1 = point(bounds.origin.x + px(x0 + ctrl), bounds.origin.y + px(y0));
                        let c2 = point(bounds.origin.x + px(x1 - ctrl), bounds.origin.y + px(y1));
                        let mut path = PathBuilder::stroke(px(width));
                        path.move_to(p0);
                        path.cubic_bezier_to(p1, c1, c2);
                        if let Ok(built) = path.build() {
                            w.paint_path(built, col);
                        }
                        let aw = 6.5 * zoom;
                        let ah = 4.2 * zoom;
                        let mut head = PathBuilder::stroke(px(width));
                        head.move_to(point(
                            bounds.origin.x + px(x1 - aw),
                            bounds.origin.y + px(y1 - ah),
                        ));
                        head.line_to(p1);
                        head.line_to(point(
                            bounds.origin.x + px(x1 - aw),
                            bounds.origin.y + px(y1 + ah),
                        ));
                        if let Ok(built) = head.build() {
                            w.paint_path(built, col);
                        }
                    };

                for (fid, tid, fp, tp, trig, is_sel) in &edges_for_canvas {
                    let x0 = (fp.0 + NODE_W) * zoom + pan.0;
                    let y0 = (fp.1 + NODE_H * 0.5) * zoom + pan.1;
                    let x1 = tp.0 * zoom + pan.0;
                    let y1 = (tp.1 + NODE_H * 0.5) * zoom + pan.1;
                    let is_in = sel_node_owned.as_deref() == Some(tid.as_str());
                    let is_out = sel_node_owned.as_deref() == Some(fid.as_str());
                    let (col, width) = if *is_sel {
                        (edge_selected, 2.6)
                    } else if is_out {
                        (edge_selected, 2.4)
                    } else if is_in {
                        (edge_related, 2.4)
                    } else if has_sel_node {
                        (edge_dimmed, 1.4)
                    } else {
                        let c = match trig {
                            DependencyTrigger::OnSuccess => edge_default,
                            DependencyTrigger::Always => edge_always,
                            DependencyTrigger::OnFailure => edge_fail,
                        };
                        (c, 1.8)
                    };
                    draw_arrow(w, x0, y0, x1, y1, col, width);
                }

                // 正在拖拽拉线预览
                if let Some((fp, cursor, would_cycle)) = wire_draw {
                    let x0 = (fp.0 + NODE_W) * zoom + pan.0;
                    let y0 = (fp.1 + NODE_H * 0.5) * zoom + pan.1;
                    let x1 = cursor.0 * zoom + pan.0;
                    let y1 = cursor.1 * zoom + pan.1;
                    let col = if would_cycle {
                        edge_fail
                    } else {
                        edge_selected
                    };
                    draw_arrow(w, x0, y0, x1, y1, col, 2.2);
                }
            },
        )
        .size_full();

        // 交互式连线中点徽章（默认 12px 圆点减少交叉拥挤，选中或非成功条件时展开标签）
        let mut edge_chips = Vec::new();
        for (from_id, to_id, fp, tp, trig, is_sel) in edges_draw.into_iter() {
            let x0 = (fp.0 + NODE_W) * zoom + pan.0;
            let y0 = (fp.1 + NODE_H * 0.5) * zoom + pan.1;
            let x1 = tp.0 * zoom + pan.0;
            let y1 = (tp.1 + NODE_H * 0.5) * zoom + pan.1;
            let mx = (x0 + x1) * 0.5;
            let my = (y0 + y1) * 0.5;
            let expand = is_sel || trig != DependencyTrigger::OnSuccess;
            let f_click = from_id.clone();
            let t_click = to_id.clone();
            let chip_border = if is_sel {
                t.primary
            } else if trig == DependencyTrigger::OnFailure {
                t.danger.opacity(0.75)
            } else if trig == DependencyTrigger::Always {
                t.warning.opacity(0.75)
            } else {
                t.border.opacity(0.85)
            };
            edge_chips.push(
                div()
                    .id(SharedString::from(format!("dag-edge-{from_id}-{to_id}")))
                    .absolute()
                    .left(px(mx - if expand { 30.0 } else { 6.0 }))
                    .top(px(my - if expand { 9.0 } else { 6.0 }))
                    .when(expand, |el| el.h(px(18.)).px(px(6.0)))
                    .when(!expand, |el| el.size(px(12.)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(chip_border)
                    .bg(if is_sel { t.primary } else { t.background })
                    .hover(|s| s.border_color(t.primary).bg(t.primary.opacity(0.18)))
                    .text_size(ts.micro)
                    .text_color(if is_sel {
                        t.primary_foreground
                    } else {
                        t.muted_foreground
                    })
                    .cursor_pointer()
                    .tooltip(move |w, cx| {
                        Tooltip::new(format!(
                            "依赖边：{} → {}（{}）· 点击选中或按 Delete 删除",
                            from_id,
                            to_id,
                            trig.label()
                        ))
                        .build(w, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(o) = &mut v.ops {
                                o.cicd.selected_job_id = None;
                                o.cicd.selected_edge = Some((f_click.clone(), t_click.clone()));
                                cx.notify();
                            }
                        }),
                    )
                    .when(expand, |el| el.child(trig.label())),
            );
        }

        // 上层绝对定位 DAG 节点卡片（外层无 overflow_hidden 以免裁剪突出端口，内层承载色条与圆角裁剪）
        let mut node_cards = Vec::new();
        let active_wire = state.wiring_edge.clone();
        for (idx, job) in jobs.iter().enumerate() {
            let (jx, jy) = effective_node_pos(job, idx);
            let sx = jx * zoom + pan.0;
            let sy = jy * zoom + pan.1;
            let is_sel = selected_id == Some(job.id.as_str());
            let is_related = upstream_ids.contains(&job.id) || downstream_ids.contains(&job.id);
            let is_wire_target = active_wire
                .as_ref()
                .and_then(|w| w.hover_target_id.as_deref())
                == Some(job.id.as_str());
            let wire_bad = is_wire_target && active_wire.as_ref().is_some_and(|w| w.would_cycle);

            let jid_chk = job.id.clone();
            let jid_drag = job.id.clone();
            let jid_port_out = job.id.clone();
            let start_pos = (jx, jy);
            let step_cnt = job.steps.iter().filter(|s| s.enabled).count();
            let total_steps = job.steps.len();
            let (role_lbl, role_tone) = job_role_badge(job);
            let role_accent = job_role_accent(role_tone, cx);
            let repo_label = job
                .repo_binding
                .as_ref()
                .map(|b| {
                    state
                        .sources
                        .get(&b.repo_rel)
                        .map(|s| truncate_chars(&s.label(), 22))
                        .unwrap_or_else(|| b.repo_rel.clone())
                })
                .unwrap_or_else(|| "无仓任务".into());
            let has_bump_push = job.steps.iter().any(|s| {
                s.enabled && matches!(&s.kind, StepKind::VersionBump(v) if v.auto_commit_push)
            });

            let card_inner = h_flex()
                .size_full()
                .items_stretch()
                .overflow_hidden()
                .rounded(px(8.))
                .border_1()
                .border_color(if wire_bad {
                    t.danger
                } else if is_wire_target || is_sel {
                    t.primary
                } else if is_related {
                    t.info.opacity(0.8)
                } else {
                    t.border
                })
                .bg(if !job.enabled {
                    t.muted.opacity(0.45)
                } else if is_sel {
                    t.list_active
                } else {
                    t.popover
                })
                .when(!job.enabled, |el| el.opacity(0.72))
                .child(
                    v_flex()
                        .py_2()
                        .pl_1p5()
                        .flex_shrink_0()
                        .child(div().w(px(3.)).flex_1().rounded_full().bg(role_accent)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .px_2p5()
                        .py_2()
                        .justify_between()
                        // 节点标题行
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .child(
                                            Checkbox::new(SharedString::from(format!(
                                                "dag-en-{}",
                                                job.id
                                            )))
                                            .checked(job.enabled)
                                            .disabled(busy)
                                            .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                                let mut linked_cnt = 0usize;
                                                if let Some(o) = &mut v.ops {
                                                    let smart = o.cicd.smart_link_select;
                                                    if let Some(pipe) =
                                                        o.cicd.active_pipeline_mut()
                                                    {
                                                        linked_cnt = cicd_v2::set_job_enabled_smart(
                                                            &mut pipe.jobs,
                                                            &jid_chk,
                                                            *val,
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
                                        ),
                                )
                                .child(
                                    shell::icon(job_icon_name(job))
                                        .size(px(13.))
                                        .flex_shrink_0()
                                        .text_color(if is_sel {
                                            t.primary
                                        } else {
                                            t.muted_foreground
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(job.name.clone()),
                                ),
                        )
                        // 节点源码摘要
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(ts.caption)
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .child(repo_label),
                        )
                        // 节点底部状态徽章行
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1()
                                .items_center()
                                .child(shell::badge(role_lbl, role_tone, cx))
                                .child(shell::badge(
                                    format!("{step_cnt}/{total_steps} 步"),
                                    shell::Tone::Neutral,
                                    cx,
                                ))
                                .when(has_bump_push, |h| {
                                    h.child(shell::badge("含推送", shell::Tone::Warning, cx))
                                })
                                .when_some(job.resource_group.as_ref(), |h, grp| {
                                    h.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ts.micro)
                                            .font_family(t.mono_font_family.clone())
                                            .text_color(t.warning)
                                            .child(format!("锁:{grp}")),
                                    )
                                }),
                        ),
                );

            let card = div()
                .id(SharedString::from(format!("dag-node-{}", job.id)))
                .relative()
                .absolute()
                .left(px(sx))
                .top(px(sy))
                .w(px(NODE_W * zoom))
                .h(px(NODE_H * zoom))
                .cursor_grab()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(o) = &mut v.ops {
                            o.cicd.selected_edge = None;
                            o.cicd.selected_job_id = Some(jid_drag.clone());
                            o.cicd.inspector_collapsed = false;
                            if !o.cicd.running {
                                o.cicd.dragging_node = Some(DraggingDagNode {
                                    job_id: jid_drag.clone(),
                                    start_mouse: (ev.position.x.as_f32(), ev.position.y.as_f32()),
                                    start_pos,
                                    moved: false,
                                });
                            }
                            cx.notify();
                        }
                    }),
                )
                .child(card_inner)
                // 左侧输入端口（In-Port）
                .child(
                    div()
                        .id(SharedString::from(format!("dag-in-{}", job.id)))
                        .absolute()
                        .left(px(-7.0))
                        .top(px(NODE_H * zoom * 0.5 - 7.0))
                        .size(px(14.))
                        .rounded_full()
                        .border_1()
                        .border_color(if wire_bad {
                            t.danger
                        } else if is_wire_target {
                            t.primary
                        } else {
                            t.muted_foreground.opacity(0.55)
                        })
                        .bg(if wire_bad {
                            t.danger.opacity(0.25)
                        } else if is_wire_target {
                            t.primary.opacity(0.25)
                        } else {
                            t.background
                        }),
                )
                // 右侧输出端口（Out-Port，按住拖动建立依赖连线）
                .child(
                    div()
                        .id(SharedString::from(format!("dag-out-{}", job.id)))
                        .absolute()
                        .right(px(-7.0))
                        .top(px(NODE_H * zoom * 0.5 - 7.0))
                        .size(px(14.))
                        .rounded_full()
                        .border_1()
                        .border_color(t.primary.opacity(0.75))
                        .bg(t.background)
                        .cursor_crosshair()
                        .hover(|s| s.bg(t.primary.opacity(0.22)))
                        .tooltip(|w, cx| {
                            Tooltip::new("按住拖拽到另一节点建立 DAG 依赖边（自动防环）")
                                .build(w, cx)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(o) = &mut v.ops
                                    && !o.cicd.running
                                {
                                    let origin = o.cicd.canvas_origin.get();
                                    let z = o.cicd.studio_zoom.clamp(0.65, 1.5);
                                    let p = o.cicd.studio_pan;
                                    o.cicd.wiring_edge = Some(WiringDagEdge {
                                        from_job_id: jid_port_out.clone(),
                                        cursor_canvas: (
                                            (ev.position.x.as_f32() - origin.0 - p.0) / z,
                                            (ev.position.y.as_f32() - origin.1 - p.1) / z,
                                        ),
                                        hover_target_id: None,
                                        would_cycle: false,
                                    });
                                    cx.notify();
                                }
                            }),
                        ),
                );

            node_cards.push(card);
        }

        // 右下角悬浮半透明缩放控制胶囊
        let zoom_hud = h_flex()
            .id("studio-zoom-hud")
            .absolute()
            .bottom_3()
            .right_3()
            .px_1p5()
            .py_1()
            .gap(px(2.))
            .items_center()
            .rounded_full()
            .border_1()
            .border_color(t.border.opacity(0.85))
            .bg(t.popover.opacity(0.92))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("studio-zoom-out")
                    .xsmall()
                    .ghost()
                    .label("-")
                    .tooltip("缩小画布")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.studio_zoom = (o.cicd.studio_zoom - 0.1).clamp(0.65, 1.5);
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .w(px(38.))
                    .text_center()
                    .text_size(ts.caption)
                    .font_family(t.mono_font_family.clone())
                    .font_features(shell::tabular_figures())
                    .text_color(t.muted_foreground)
                    .child(format!("{}%", (zoom * 100.0).round() as i32)),
            )
            .child(
                Button::new("studio-zoom-in")
                    .xsmall()
                    .ghost()
                    .label("+")
                    .tooltip("放大画布")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.studio_zoom = (o.cicd.studio_zoom + 0.1).clamp(0.65, 1.5);
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("studio-zoom-fit")
                    .xsmall()
                    .ghost()
                    .label("适配")
                    .tooltip("自适应缩放以完整查看全部 DAG 节点")
                    .disabled(jobs.is_empty())
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops
                            && let Some(pipe) = o.cicd.active_pipeline()
                            && !pipe.jobs.is_empty()
                        {
                            let (vw, vh) = o.cicd.canvas_size.get();
                            let mut min_x = f32::MAX;
                            let mut min_y = f32::MAX;
                            let mut max_x = f32::MIN;
                            let mut max_y = f32::MIN;
                            for (i, j) in pipe.jobs.iter().enumerate() {
                                let (x, y) = effective_node_pos(j, i);
                                min_x = min_x.min(x);
                                min_y = min_y.min(y);
                                max_x = max_x.max(x + NODE_W);
                                max_y = max_y.max(y + NODE_H);
                            }
                            let pad = 48.0_f32;
                            let content_w = (max_x - min_x + pad * 2.0).max(1.0);
                            let content_h = (max_y - min_y + pad * 2.0).max(1.0);
                            let zx = (vw.max(320.0) / content_w).min(1.1);
                            let zy = (vh.max(240.0) / content_h).min(1.1);
                            let z = zx.min(zy).clamp(0.65, 1.5);
                            let ox = (vw - (max_x - min_x) * z) * 0.5 - min_x * z;
                            let oy = ((vh - (max_y - min_y) * z) * 0.5 - min_y * z)
                                .max(36.0 - min_y * z);
                            o.cicd.studio_zoom = z;
                            o.cicd.studio_pan = (ox, oy);
                            cx.notify();
                        }
                    })),
            );

        let canvas_surface = div()
            .id("studio-dag-surface")
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .bg(t.muted.opacity(0.08))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.selected_edge = None;
                        o.cicd.selected_job_id = None;
                        o.cicd.panning_canvas = Some((
                            (ev.position.x.as_f32(), ev.position.y.as_f32()),
                            o.cicd.studio_pan,
                        ));
                        cx.notify();
                    }
                }),
            )
            .child(vector_layer)
            .children(wave_headers)
            .when(jobs.is_empty(), |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(shell::empty(
                            "git-merge",
                            "当前流水线暂无 DAG 节点",
                            "点击左上角「添加节点」选择通用模板，或前往「配置 → 模板与脚本」一键探测仓库。",
                            cx,
                        )),
                )
            })
            .children(edge_chips)
            .children(node_cards)
            .child(zoom_hud)
            .when(active_wire.as_ref().is_some_and(|w| w.would_cycle), |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom_3()
                        .left_3()
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .border_1()
                        .border_color(t.danger)
                        .bg(t.danger.opacity(0.12))
                        .text_xs()
                        .text_color(t.danger)
                        .child("不能建立该依赖连线：会形成 DAG 循环依赖"),
                )
            });

        v_flex()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .child(canvas_toolbar)
            .child(canvas_surface)
    }
}
