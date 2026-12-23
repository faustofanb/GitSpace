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
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let zoom = state.studio_zoom.clamp(0.65, 1.5);
        let pan = state.studio_pan;
        let pipe = state.active_pipeline();
        let jobs = pipe.map(|p| p.jobs.clone()).unwrap_or_default();
        let dag_validation = cicd_v2::validate_dag(&jobs);
        let dag_ok = dag_validation.is_ok();
        let dag_msg = match &dag_validation {
            Ok(a) => format!("DAG 正常 · {} 波", a.waves.len()),
            Err(e) => format!("DAG 异常 · {}", e.message),
        };
        let enabled_cnt = jobs.iter().filter(|j| j.enabled).count();

        // 顶部精简环境连接就绪胶囊（取代原超长第二排服务器参数条）
        let env_ready_pill = {
            let env_v2 = state.current_env_v2();
            let ssh_ok = env_v2
                .and_then(|e| e.first_ssh())
                .is_some_and(|(_, s)| !s.host.trim().is_empty());
            let api_ok = env_v2
                .and_then(|e| e.first_http_api())
                .is_some_and(|(_, a)| !a.base_url.trim().is_empty());
            let conf_ok = state
                .current_env_preview()
                .is_some_and(|p| p.conf_exists && p.conf_is_0600);
            let label = match (ssh_ok, api_ok) {
                (true, true) => format!("SSH+API 就绪{}", if conf_ok { " · 0600" } else { "" }),
                (true, false) => format!(
                    "SSH 就绪 · API 未配{}",
                    if conf_ok { " · 0600" } else { "" }
                ),
                (false, true) => "API 就绪 · SSH 未配".to_owned(),
                (false, false) => "未配置连接档案".to_owned(),
            };
            let tone = if ssh_ok || api_ok {
                shell::Tone::Success
            } else {
                shell::Tone::Warning
            };
            div()
                .id("studio-env-ready-pill")
                .flex_shrink_0()
                .cursor_pointer()
                .tooltip(|w, cx| Tooltip::new("点击打开统一配置中心 → 环境与连接").build(w, cx))
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.view_mode = CicdViewMode::Config;
                        o.cicd.config_section = CicdConfigSection::Environments;
                        o.cicd.config_env_idx = o.cicd.active_env;
                        cx.notify();
                    }
                }))
                .child(shell::badge(label, tone, cx))
        };

        let owner_add = cx.weak_entity();
        let owner_yaml = cx.weak_entity();
        let has_groups = !ops.groups.is_empty();
        let inspector_collapsed = state.inspector_collapsed;

        let canvas_toolbar = h_flex()
            .id("studio-canvas-toolbar")
            .flex_shrink_0()
            .h(px(38.))
            .px_3()
            .gap_1p5()
            .items_center()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(t.border)
            .bg(t.muted.opacity(0.16))
            .child(
                Button::new("studio-add-job")
                    .xsmall()
                    .primary()
                    .icon(shell::icon("plus").size(px(12.)))
                    .label("添加节点")
                    .disabled(busy)
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.label("选择通用节点模板");
                        for tpl in JobTemplateKind::ALL {
                            let o = owner_add.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!(
                                    "{} — {}",
                                    tpl.label(),
                                    tpl.description()
                                ))
                                .icon(shell::menu_icon("plus"))
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.add_dag_job_from_template(tpl, cx);
                                    });
                                }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("studio-auto-layout")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("git-merge").size(px(11.)))
                    .label("自动整理")
                    .tooltip("按 DAG 拓扑深度分层自动排列全部节点位置")
                    .disabled(busy || jobs.is_empty())
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops
                            && let Some(pipe) = o.cicd.active_pipeline_mut()
                        {
                            cicd_v2::auto_layout_pipeline(&mut pipe.jobs);
                            o.cicd.studio_pan = (0.0, 0.0);
                        }
                        v.persist_cicd_config_v2("已自动整理 DAG 节点布局", cx);
                    })),
            )
            .child(
                div()
                    .id("studio-dag-check")
                    .flex_shrink_0()
                    .child(shell::badge(
                        dag_msg.clone(),
                        if dag_ok {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    )),
            )
            .child(shell::divider_v(cx))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_features(shell::tabular_figures())
                    .text_color(t.muted_foreground)
                    .child(format!("启用 {enabled_cnt}/{}", jobs.len())),
            )
            .child(
                Button::new("studio-sel-all")
                    .xsmall()
                    .ghost()
                    .label("全选")
                    .disabled(busy || jobs.is_empty())
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops
                            && let Some(pipe) = o.cicd.active_pipeline_mut()
                        {
                            for j in &mut pipe.jobs {
                                j.enabled = true;
                            }
                        }
                        v.persist_cicd_config_v2("已勾选全部节点", cx);
                    })),
            )
            .child(
                Button::new("studio-sel-none")
                    .xsmall()
                    .ghost()
                    .label("清选")
                    .disabled(busy || jobs.is_empty())
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops
                            && let Some(pipe) = o.cicd.active_pipeline_mut()
                        {
                            for j in &mut pipe.jobs {
                                j.enabled = false;
                            }
                        }
                        v.persist_cicd_config_v2("已清空节点勾选", cx);
                    })),
            )
            .child(
                Button::new("studio-src-primary")
                    .xsmall()
                    .ghost()
                    .label("全部主检出")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            for (rel, ch) in &o.cicd.choices.clone() {
                                if let Some(first) = ch.checkouts.first() {
                                    o.cicd.sources.insert(
                                        rel.clone(),
                                        CicdSource::CurrentCheckout {
                                            path: first.path.clone(),
                                            label: first.label.clone(),
                                        },
                                    );
                                }
                            }
                            cx.notify();
                        }
                    })),
            )
            .when(has_groups, |b| {
                b.child(
                    Button::new("studio-src-req")
                        .xsmall()
                        .ghost()
                        .label("对齐需求树")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops
                                && let Some(g) = o.groups.get(o.current)
                            {
                                for (repo, root) in &g.board.roots {
                                    let rel = o
                                        .cicd
                                        .choices
                                        .iter()
                                        .find(|(k, ch)| {
                                            *k == repo
                                                || ch.repo_root.file_name().and_then(|n| n.to_str())
                                                    == Some(repo.as_str())
                                        })
                                        .map(|(k, _)| k.clone())
                                        .unwrap_or_else(|| repo.clone());
                                    o.cicd.sources.insert(
                                        rel,
                                        CicdSource::CurrentCheckout {
                                            path: root.cwd.clone(),
                                            label: format!("需求树 · {}", root.binding.branch),
                                        },
                                    );
                                }
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                Button::new("studio-yaml-menu")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("file-code").size(px(12.)))
                    .label("YAML")
                    .tooltip("无明文凭据导出或导入 .gitspace/pipelines/*.yaml")
                    .dropdown_menu(move |menu, _, _| {
                        let (o1, o2, o3) =
                            (owner_yaml.clone(), owner_yaml.clone(), owner_yaml.clone());
                        menu.item(
                            PopupMenuItem::new("导出到 .gitspace/pipelines/*.yaml")
                                .icon(shell::menu_icon("download"))
                                .on_click(move |_, _, cx| {
                                    let _ =
                                        o1.update(cx, |v, cx| v.export_active_pipeline_yaml(cx));
                                }),
                        )
                        .item(
                            PopupMenuItem::new("复制流水线 YAML 到剪贴板")
                                .icon(shell::menu_icon("copy"))
                                .on_click(move |_, _, cx| {
                                    let _ = o2.update(cx, |v, cx| {
                                        if let Some(o) = &v.ops
                                            && let Some(p) = o.cicd.active_pipeline()
                                        {
                                            let y = cicd_v2::export_pipeline_yaml(p);
                                            cx.write_to_clipboard(ClipboardItem::new_string(y));
                                            v.receipt = Some("已复制无凭据流水线 YAML".into());
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("从 YAML 文件导入流水线…")
                                .icon(shell::menu_icon("upload"))
                                .on_click(move |_, w, cx| {
                                    let _ =
                                        o3.update(cx, |v, cx| v.import_pipeline_yaml_file(w, cx));
                                }),
                        )
                    }),
            )
            .child(div().flex_1().min_w_0())
            .child(env_ready_pill)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .items_center()
                    .child(
                        Button::new("studio-zoom-out")
                            .xsmall()
                            .ghost()
                            .label("-")
                            .tooltip("缩小画布")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.studio_zoom =
                                        (o.cicd.studio_zoom - 0.1).clamp(0.65, 1.5);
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
                                    o.cicd.studio_zoom =
                                        (o.cicd.studio_zoom + 0.1).clamp(0.65, 1.5);
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                Button::new("studio-toggle-inspector")
                    .xsmall()
                    .ghost()
                    .icon(
                        shell::icon(if inspector_collapsed {
                            "panel-right-open"
                        } else {
                            "panel-right-close"
                        })
                        .size(px(12.)),
                    )
                    .tooltip("收起/展开右侧节点配置栏 (⌘B)")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.inspector_collapsed = !o.cicd.inspector_collapsed;
                            cx.notify();
                        }
                    })),
            );

        // 预先提取坐标表供矢量连线 canvas 与节点卡片共用
        let mut pos_map: BTreeMap<String, (f32, f32)> = BTreeMap::new();
        for (idx, job) in jobs.iter().enumerate() {
            pos_map.insert(job.id.clone(), effective_node_pos(job, idx));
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
        let dot_color = t.border.opacity(0.45);
        let edge_default = t.muted_foreground.opacity(0.55);
        let edge_selected = t.primary;
        let edge_fail = t.danger;
        let edge_always = t.warning;
        let edges_for_canvas = edges_draw.clone();

        // 底层 GPUI canvas：记录原点、画点阵背景、画三次贝塞尔依赖连线与方向箭头
        let vector_layer = canvas(
            move |bounds, _, _| {
                origin_cell.set((bounds.origin.x.as_f32(), bounds.origin.y.as_f32()));
            },
            move |bounds, _, w, _cx| {
                // 点阵网格
                let step = (24.0 * zoom).max(16.0);
                let ox = pan.0.rem_euclid(step);
                let oy = pan.1.rem_euclid(step);
                let bw = bounds.size.width.as_f32();
                let bh = bounds.size.height.as_f32();
                let mut gx = ox;
                while gx < bw {
                    let mut gy = oy;
                    while gy < bh {
                        w.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(gx), bounds.origin.y + px(gy)),
                                size(px(1.5), px(1.5)),
                            ),
                            dot_color,
                        ));
                        gy += step;
                    }
                    gx += step;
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
                        // 箭头三角形两条翼线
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

                for (_, _, fp, tp, trig, is_sel) in &edges_for_canvas {
                    let x0 = (fp.0 + NODE_W) * zoom + pan.0;
                    let y0 = (fp.1 + NODE_H * 0.5) * zoom + pan.1;
                    let x1 = tp.0 * zoom + pan.0;
                    let y1 = (tp.1 + NODE_H * 0.5) * zoom + pan.1;
                    let col = if *is_sel {
                        edge_selected
                    } else {
                        match trig {
                            DependencyTrigger::OnSuccess => edge_default,
                            DependencyTrigger::Always => edge_always,
                            DependencyTrigger::OnFailure => edge_fail,
                        }
                    };
                    draw_arrow(w, x0, y0, x1, y1, col, if *is_sel { 2.6 } else { 1.8 });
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

        // 交互式连线中点徽章（点击选中连线，或在右侧删边/切换触发条件）
        let mut edge_chips = Vec::new();
        for (from_id, to_id, fp, tp, trig, is_sel) in edges_draw.into_iter() {
            let x0 = (fp.0 + NODE_W) * zoom + pan.0;
            let y0 = (fp.1 + NODE_H * 0.5) * zoom + pan.1;
            let x1 = tp.0 * zoom + pan.0;
            let y1 = (tp.1 + NODE_H * 0.5) * zoom + pan.1;
            let mx = (x0 + x1) * 0.5;
            let my = (y0 + y1) * 0.5;
            let f_click = from_id.clone();
            let t_click = to_id.clone();
            edge_chips.push(
                div()
                    .id(SharedString::from(format!("dag-edge-{from_id}-{to_id}")))
                    .absolute()
                    .left(px(mx - (if is_sel { 32.0 } else { 9.0 })))
                    .top(px(my - 9.0))
                    .h(px(18.))
                    .px(px(if is_sel { 6.0 } else { 4.0 }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(if is_sel {
                        t.primary
                    } else {
                        t.border.opacity(0.85)
                    })
                    .bg(if is_sel { t.primary } else { t.background })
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
                    .child(if is_sel { trig.label() } else { "›" }),
            );
        }

        // 上层绝对定位 DAG 节点卡片
        let mut node_cards = Vec::new();
        let active_wire = state.wiring_edge.clone();
        for (idx, job) in jobs.iter().enumerate() {
            let (jx, jy) = effective_node_pos(job, idx);
            let sx = jx * zoom + pan.0;
            let sy = jy * zoom + pan.1;
            let is_sel = state.selected_job_id.as_deref() == Some(job.id.as_str());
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
            let repo_label = job
                .repo_binding
                .as_ref()
                .map(|b| {
                    state
                        .sources
                        .get(&b.repo_rel)
                        .map(|s| truncate_chars(&s.label(), 20))
                        .unwrap_or_else(|| b.repo_rel.clone())
                })
                .unwrap_or_else(|| "无仓任务".into());
            let has_bump_push = job.steps.iter().any(|s| {
                s.enabled && matches!(&s.kind, StepKind::VersionBump(v) if v.auto_commit_push)
            });

            let card = v_flex()
                .id(SharedString::from(format!("dag-node-{}", job.id)))
                .absolute()
                .left(px(sx))
                .top(px(sy))
                .w(px(NODE_W * zoom))
                .h(px(NODE_H * zoom))
                .px_3()
                .py_2()
                .justify_between()
                .rounded(px(9.))
                .border_1()
                .border_color(if wire_bad {
                    t.danger
                } else if is_wire_target || is_sel {
                    t.primary
                } else {
                    t.border
                })
                .bg(if !job.enabled {
                    t.muted.opacity(0.45)
                } else if is_sel {
                    t.background
                } else {
                    t.popover
                })
                .when(is_sel || is_wire_target, |el| el.shadow_sm())
                .when(!job.enabled, |el| el.opacity(0.72))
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
                )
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
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    Checkbox::new(SharedString::from(format!("dag-en-{}", job.id)))
                                        .checked(job.enabled)
                                        .disabled(busy)
                                        .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(pipe) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    pipe.jobs.iter_mut().find(|x| x.id == jid_chk)
                                            {
                                                j.enabled = *val;
                                            }
                                            v.persist_cicd_config_v2("已更新节点启用状态", cx);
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
                // 节点源码与步骤摘要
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
                                    .text_color(t.muted_foreground)
                                    .child(grp.clone()),
                            )
                        }),
                );

            node_cards.push(card);
        }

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
