//! 「服务泳道 × 阶段列」二维矩阵编排画布（方案 C）：
//! - 横向圆角泳道行表示单个服务/组件（`group_key`），左侧总开关一键启停整行；
//! - 纵向阶段列对应 `PipelineSpec.stages`，每列顶部提供一键切换「栅栏 · 等前置 / 流式 · 独立推进」开关；
//! - 支持拖拽节点卡片跨阶段列移动（自动执行含栅栏防环校验）以及空格子 `+` 就地补建并自动关联同行上游。
//!
//! 本视图严禁显示任何运行日志面板（日志统一在「战情」视图承载）。

use super::*;

const ROW_HDR_W: f32 = 184.0;
const STAGE_MIN_W: f32 = 164.0;
const CONN_W: f32 = 20.0;

/// 矩阵内跨阶段列拖拽载荷。
#[derive(Clone, Debug)]
struct DraggedMatrixJob {
    job_id: String,
}

/// 拖拽矩阵节点卡片时的轻量悬浮预览。
struct DraggedMatrixJobPreview {
    name: String,
    role: &'static str,
}

impl Render for DraggedMatrixJobPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .px_2p5()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .rounded(px(7.))
            .border_1()
            .border_color(t.primary.opacity(0.65))
            .bg(t.popover)
            .shadow_md()
            .child(shell::badge(self.role, shell::Tone::Primary, cx))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.name.clone()),
            )
    }
}

/// 生成不冲突的阶段 ID。
fn next_unique_stage_id(pipe: &PipelineSpec, raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let stem = clean.trim_matches('-');
    let base = if stem.is_empty() { "stage" } else { stem };
    if !pipe.stages.iter().any(|s| s.id == base) {
        return base.to_owned();
    }
    for i in 2..999 {
        let cand = format!("{base}-{i}");
        if !pipe.stages.iter().any(|s| s.id == cand) {
            return cand;
        }
    }
    format!("{base}-new")
}

/// 清洗泳道行展示名（去除细粒度后缀）。
fn clean_row_label(name: &str) -> String {
    for suffix in [
        " · 构建上传",
        " · 远端部署",
        " · 构建",
        " · 上传",
        " · 打包",
        " · 发布",
    ] {
        if let Some(base) = name.strip_suffix(suffix) {
            return base.to_owned();
        }
    }
    name.to_owned()
}

/// 推断在矩阵空格子快捷创建节点时最合适的模板类型。
fn infer_cell_template(stage: &cicd_v2::StageSpec, is_wgt_row: bool) -> JobTemplateKind {
    let sid = stage.id.to_ascii_lowercase();
    let nm = stage.name.to_ascii_lowercase();
    if sid.contains("upload") || nm.contains("上传") {
        JobTemplateKind::SshUploadOnly
    } else if sid.contains("deploy") || nm.contains("部署") || nm.contains("发布") {
        if is_wgt_row {
            JobTemplateKind::UniAppWgtPublish
        } else {
            JobTemplateKind::RemoteSshDeploy
        }
    } else if sid.contains("approve") || sid.contains("gate") || nm.contains("审批") {
        JobTemplateKind::ApprovalGate
    } else if is_wgt_row {
        JobTemplateKind::UniAppWgtBuild
    } else {
        JobTemplateKind::CustomCommand
    }
}

/// 渲染共享的矩阵/图谱顶部切换分段控件。
pub(super) fn studio_layout_switcher(
    current: StudioLayoutMode,
    owner: gpui::WeakEntity<WorkspacePreview>,
) -> impl IntoElement {
    let idx = match current {
        StudioLayoutMode::Matrix => 0,
        StudioLayoutMode::Graph => 1,
    };
    shell::segmented_bar(
        "studio-layout-seg",
        &["矩阵", "图谱"],
        idx,
        move |ix, _, cx| {
            let next = if ix == 0 {
                StudioLayoutMode::Matrix
            } else {
                StudioLayoutMode::Graph
            };
            let _ = owner.update(cx, |v, cx| {
                if let Some(o) = &mut v.ops
                    && o.cicd.studio_layout != next
                {
                    o.cicd.studio_layout = next;
                    cx.notify();
                }
            });
        },
    )
}

impl WorkspacePreview {
    /// 渲染方案 C「服务泳道 × 阶段列」弹性响应式矩阵画布（固定列头 + 阶段流向箭标 + 上下游依赖高亮）。
    pub(super) fn render_matrix_canvas(
        &self,
        ops: &Ops,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &ops.cicd;
        let busy = state.running;
        let pipe = state.active_pipeline();
        let jobs = pipe.map(|p| p.jobs.clone()).unwrap_or_default();
        let raw_stages = pipe.map(|p| p.stages.clone()).unwrap_or_default();
        let stages = cicd_v2::ordered_stages(&raw_stages);
        let dag_validation = cicd_v2::validate_pipeline_dag(&raw_stages, &jobs);
        let dag_ok = dag_validation.is_ok();
        let has_stages = !stages.is_empty();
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
        let split_2_cnt = jobs
            .iter()
            .filter(|j| cicd_v2::can_split_job(j, cicd_v2::JobSplitMode::BuildUploadAndDeploy))
            .count();
        let split_3_cnt = jobs
            .iter()
            .filter(|j| {
                cicd_v2::can_split_job(j, cicd_v2::JobSplitMode::BuildUploadDeployThreeStage)
            })
            .count();
        let needs_matrix_upgrade =
            !jobs.is_empty() && (!has_stages || split_2_cnt > 0 || split_3_cnt > 0);

        let toolbar = self.render_studio_toolbar(ops, dag_ok, dag_badge_label, dag_tooltip, cx);
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);

        // 预计算选中节点的直接上游/下游依赖集合，用于矩阵联动高亮。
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

        // 若未配置阶段列或仍存在复合节点，顶部呈现柔和引导升级条。
        let upgrade_banner = needs_matrix_upgrade.then(|| {
            let reason = if !has_stages {
                "当前流水线尚未启用阶段列栅栏模型，建议一键升级为方案 C「构建 → 上传 → 后端部署 → 其他端部署」4 列并行矩阵。"
            } else {
                "检测到仍存在可拆分的复合节点，一键升级即可拆分为独立构建 / 上传 / 部署节点并整齐落入 4 列矩阵。"
            };
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(t.primary.opacity(0.28))
                .bg(t.primary.opacity(0.06))
                .child(
                    shell::icon("sparkles")
                        .size(px(13.))
                        .text_color(t.primary)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(t.foreground)
                        .child(reason),
                )
                .child(
                    Button::new("matrix-banner-upgrade")
                        .xsmall()
                        .primary()
                        .label("立即升级为 4 列并行矩阵")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.run_upgrade_to_matrix_stages(cx);
                        })),
                )
        });

        // 构造矩阵显示列（未定义 stages 时临时按拓扑波次生成只读预览列）。
        let effective_cols: Vec<cicd_v2::StageSpec> = if has_stages {
            stages.clone()
        } else {
            let wave_cnt = dag_validation
                .as_ref()
                .map(|a| a.waves.len())
                .unwrap_or(1)
                .max(1);
            (0..wave_cnt)
                .map(|i| cicd_v2::StageSpec {
                    id: format!("__wave_{i}"),
                    name: format!("第 {} 波", i + 1),
                    order: i as i32,
                    barrier: false,
                })
                .collect()
        };
        let wave_of_job: BTreeMap<String, usize> = if !has_stages && let Ok(ref a) = dag_validation
        {
            a.depths.clone()
        } else {
            BTreeMap::new()
        };

        // 判断是否存在未归入任何阶段列的孤儿节点（追加一个兼容列以免隐藏节点）。
        let stage_id_set: BTreeSet<&str> = effective_cols.iter().map(|s| s.id.as_str()).collect();
        let has_unassigned = has_stages
            && jobs.iter().any(|j| {
                j.stage_id
                    .as_deref()
                    .is_none_or(|sid| !stage_id_set.contains(sid))
            });
        let mut display_cols = effective_cols.clone();
        if has_unassigned {
            display_cols.push(cicd_v2::StageSpec {
                id: "__unassigned".into(),
                name: "未分配阶段".into(),
                order: i32::MAX,
                barrier: false,
            });
        }

        // 将全部节点分组为有序「服务泳道行」。
        struct SwimRow {
            key: String,
            group_key: Option<String>,
            label: String,
            source_hint: Option<String>,
            is_wgt: bool,
            jobs: Vec<JobSpec>,
            priority: u8,
            first_idx: usize,
        }
        let mut row_map: BTreeMap<String, SwimRow> = BTreeMap::new();
        for (idx, job) in jobs.iter().enumerate() {
            let row_key = job
                .group_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| job.id.clone());
            let is_backend = matches!(
                job.stage_id.as_deref(),
                Some("deploy-backend" | "deploy-infra")
            ) || matches!(
                job.lane_id.as_deref(),
                Some("backend" | "deploy-backend" | "infra" | "deploy-infra")
            );
            let is_wgt = row_key.ends_with("-wgt")
                || job.steps.iter().any(|s| {
                    matches!(s.kind, StepKind::ArchivePack(ref p) if p.format == cicd_v2::ArchiveFormat::Wgt)
                });
            let prio = if job.group_key.is_none() {
                3
            } else if is_backend {
                0
            } else if is_wgt {
                2
            } else {
                1
            };
            let src_hint = job.repo_binding.as_ref().map(|rb| {
                state
                    .sources
                    .get(&rb.repo_rel)
                    .map(|s| truncate_chars(&s.label(), 22))
                    .unwrap_or_else(|| rb.repo_rel.clone())
            });
            let entry = row_map.entry(row_key.clone()).or_insert_with(|| SwimRow {
                key: row_key.clone(),
                group_key: job.group_key.clone(),
                label: clean_row_label(&job.name),
                source_hint: src_hint.clone(),
                is_wgt,
                jobs: Vec::new(),
                priority: prio,
                first_idx: idx,
            });
            entry.priority = entry.priority.min(prio);
            entry.first_idx = entry.first_idx.min(idx);
            if entry.source_hint.is_none() && src_hint.is_some() {
                entry.source_hint = src_hint;
            }
            entry.jobs.push(job.clone());
        }
        let mut rows: Vec<SwimRow> = row_map.into_values().collect();
        rows.sort_by_key(|r| (r.priority, r.first_idx, r.key.clone()));

        let content_min_w = ROW_HDR_W
            + display_cols.len() as f32 * STAGE_MIN_W
            + display_cols.len().saturating_sub(1) as f32 * CONN_W
            + 32.0;
        let barrier_flags: Vec<bool> = display_cols
            .iter()
            .map(|c| has_stages && c.id != "__unassigned" && c.barrier)
            .collect();

        // 矩阵列头行（弹性等宽分布 + 阶段序号 + 阶段间流向箭标/栅栏标线）。
        let total_real_stages = stages.len();
        let mut header_row = h_flex()
            .w_full()
            .pl(px(1.))
            .pr(px(9.))
            .items_stretch()
            .child(
                v_flex()
                    .w(px(ROW_HDR_W))
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .justify_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.popover)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("服务泳道"),
                    )
                    .child(
                        div()
                            .text_size(ts.micro)
                            .text_color(t.muted_foreground)
                            .child(format!("{} 行 · 勾选启停整行", rows.len())),
                    ),
            );
        for (ci, col) in display_cols.iter().enumerate() {
            let is_real_col = has_stages && col.id != "__unassigned";
            let is_barrier = barrier_flags.get(ci).copied().unwrap_or(false);
            let col_job_cnt = jobs
                .iter()
                .filter(|j| {
                    if !has_stages {
                        wave_of_job.get(&j.id).copied().unwrap_or(0) == ci
                    } else if col.id == "__unassigned" {
                        j.stage_id
                            .as_deref()
                            .is_none_or(|sid| !stage_id_set.contains(sid))
                    } else {
                        j.stage_id.as_deref() == Some(col.id.as_str())
                    }
                })
                .count();
            let is_first_real = is_real_col && ci == 0;
            let is_last_real = is_real_col && ci + 1 >= total_real_stages;
            let col_id_tog = col.id.clone();
            let col_id_drop = col.id.clone();
            let col_id_menu = col.id.clone();
            let col_name_menu = col.name.clone();
            let barrier_on = col.barrier;
            let owner_col = cx.weak_entity();
            let accent = if is_barrier { t.warning } else { t.primary };
            if ci > 0 {
                header_row = header_row.child(
                    div()
                        .id(SharedString::from(format!("matrix-col-conn-{ci}")))
                        .w(px(CONN_W))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_barrier, |el| {
                            el.tooltip(|w, cx| {
                                Tooltip::new("同步栅栏：须等待前序阶段全部成功").build(w, cx)
                            })
                            .child(
                                h_flex()
                                    .gap(px(1.))
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(2.))
                                            .h(px(24.))
                                            .rounded_full()
                                            .bg(t.warning.opacity(0.75)),
                                    )
                                    .child(
                                        shell::icon("chevron-right")
                                            .size(px(11.))
                                            .text_color(t.warning.opacity(0.85)),
                                    ),
                            )
                        })
                        .when(!is_barrier, |el| {
                            el.child(
                                shell::icon("chevron-right")
                                    .size(px(13.))
                                    .text_color(t.muted_foreground.opacity(0.55)),
                            )
                        }),
                );
            } else {
                header_row = header_row.child(div().w(px(10.)).flex_shrink_0());
            }
            let hdr_card = v_flex()
                .id(SharedString::from(format!("matrix-col-hdr-{}", col.id)))
                .flex_1()
                .min_w(px(STAGE_MIN_W))
                .overflow_hidden()
                .rounded(px(8.))
                .border_1()
                .border_color(if is_barrier {
                    t.warning.opacity(0.55)
                } else {
                    t.border
                })
                .bg(if is_barrier {
                    t.warning.opacity(0.06)
                } else {
                    t.popover
                })
                .when(is_real_col && !busy, |el| {
                    let d_sid = col_id_drop.clone();
                    el.drag_over::<DraggedMatrixJob>(|style, _, _, cx| {
                        style
                            .border_1()
                            .border_color(cx.theme().primary)
                            .bg(cx.theme().primary.opacity(0.1))
                    })
                    .on_drop(cx.listener(move |v, drag: &DraggedMatrixJob, _, cx| {
                        let mut err_msg = None;
                        let mut unchanged = false;
                        if let Some(o) = &mut v.ops
                            && let Some(p) = o.cicd.active_pipeline_mut()
                        {
                            if p.jobs.iter().any(|j| {
                                j.id == drag.job_id
                                    && j.stage_id.as_deref() == Some(d_sid.as_str())
                            }) {
                                unchanged = true;
                            } else if let Err(e) = cicd_v2::move_job_to_stage(
                                &p.stages,
                                &mut p.jobs,
                                &drag.job_id,
                                Some(d_sid.clone()),
                                None,
                            ) {
                                err_msg = Some(format!("无法移动节点到该阶段：{}", e.message));
                            }
                        }
                        if unchanged {
                            return;
                        }
                        if let Some(msg) = err_msg {
                            v.error = Some(msg);
                            cx.notify();
                        } else {
                            v.persist_cicd_config_v2("已移动节点阶段列并刷新矩阵", cx);
                        }
                    }))
                })
                .child(
                    v_flex()
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .size(px(18.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(accent.opacity(0.16))
                                        .text_color(accent)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(ts.micro)
                                        .font_weight(FontWeight::BOLD)
                                        .font_features(shell::tabular_figures())
                                        .child(format!("{}", ci + 1)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(col.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .font_features(shell::tabular_figures())
                                        .text_color(t.muted_foreground)
                                        .child(format!("{col_job_cnt}")),
                                )
                                .when(is_real_col, |r| {
                                    r.child(
                                        Button::new(SharedString::from(format!(
                                            "matrix-col-more-{}",
                                            col.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("ellipsis").size(px(12.)))
                                        .disabled(busy)
                                        .dropdown_menu(move |menu, _, _| {
                                            let (o_rn, o_l, o_r, o_del) = (
                                                owner_col.clone(),
                                                owner_col.clone(),
                                                owner_col.clone(),
                                                owner_col.clone(),
                                            );
                                            let (s_rn, s_l, s_r, s_del) = (
                                                col_id_menu.clone(),
                                                col_id_menu.clone(),
                                                col_id_menu.clone(),
                                                col_id_menu.clone(),
                                            );
                                            let nm = col_name_menu.clone();
                                            menu.item(
                                                PopupMenuItem::new("重命名阶段…").on_click(
                                                    move |_, w, cx| {
                                                        let _ = o_rn.update(cx, |v, cx| {
                                                            v.open_rename_stage_dialog(
                                                                s_rn.clone(),
                                                                nm.clone(),
                                                                w,
                                                                cx,
                                                            );
                                                        });
                                                    },
                                                ),
                                            )
                                            .item(
                                                PopupMenuItem::new("向左移动一列")
                                                    .disabled(is_first_real)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = o_l.update(cx, |v, cx| {
                                                            v.move_stage_column(&s_l, -1, cx);
                                                        });
                                                    }),
                                            )
                                            .item(
                                                PopupMenuItem::new("向右移动一列")
                                                    .disabled(is_last_real)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = o_r.update(cx, |v, cx| {
                                                            v.move_stage_column(&s_r, 1, cx);
                                                        });
                                                    }),
                                            )
                                            .separator()
                                            .item(
                                                PopupMenuItem::new("删除阶段列（需先清空节点）")
                                                    .disabled(col_job_cnt > 0)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = o_del.update(cx, |v, cx| {
                                                            v.delete_empty_stage_column(
                                                                &s_del, cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                        }),
                                    )
                                }),
                        )
                        .when(is_real_col && ci > 0, |v| {
                            v.child(
                                h_flex().w_full().child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "matrix-barrier-tog-{}",
                                            col.id
                                        )))
                                        .cursor_pointer()
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(if barrier_on {
                                                "当前为「栅栏」：须等待前面全部列成功才执行。点击切换为「流式」"
                                            } else {
                                                "当前为「流式」：各行仅按自身依赖推进。点击切换为「栅栏」"
                                            })
                                            .build(w, cx)
                                        })
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if v.ops.as_ref().is_some_and(|o| o.cicd.running) {
                                                return;
                                            }
                                            let mut err_msg = None;
                                            let mut new_state = false;
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(idx) = p
                                                    .stages
                                                    .iter()
                                                    .position(|s| s.id == col_id_tog)
                                            {
                                                let cand_on = !p.stages[idx].barrier;
                                                let mut cand_stages = p.stages.clone();
                                                cand_stages[idx].barrier = cand_on;
                                                if let Err(e) = cicd_v2::validate_pipeline_dag(
                                                    &cand_stages,
                                                    &p.jobs,
                                                ) {
                                                    err_msg = Some(format!(
                                                        "无法切换该列栅栏：{}",
                                                        e.message
                                                    ));
                                                } else {
                                                    p.stages[idx].barrier = cand_on;
                                                    new_state = cand_on;
                                                }
                                            }
                                            if let Some(msg) = err_msg {
                                                v.error = Some(msg);
                                                cx.notify();
                                            } else {
                                                v.persist_cicd_config_v2(
                                                    if new_state {
                                                        "已开启该阶段同步栅栏"
                                                    } else {
                                                        "已切换该阶段为流式推进"
                                                    },
                                                    cx,
                                                );
                                            }
                                        }))
                                        .child(shell::badge(
                                            if barrier_on {
                                                "栅栏 · 等前置"
                                            } else {
                                                "流式推进"
                                            },
                                            if barrier_on {
                                                shell::Tone::Warning
                                            } else {
                                                shell::Tone::Neutral
                                            },
                                            cx,
                                        )),
                                ),
                            )
                        })
                        .when(is_real_col && ci == 0, |v| {
                            v.child(
                                h_flex()
                                    .w_full()
                                    .child(shell::badge("起点 · 并行", shell::Tone::Success, cx)),
                            )
                        }),
                );
            header_row = header_row.child(hdr_card);
        }

        // 横向服务泳道行列表（每个服务一条圆角水平条带）。
        let mut swimlane_rows = Vec::new();
        for row in rows {
            let row_en_cnt = row.jobs.iter().filter(|j| j.enabled).count();
            let row_tot_cnt = row.jobs.len();
            let all_enabled = row_en_cnt == row_tot_cnt && row_tot_cnt > 0;
            let row_gk = row.group_key.clone();
            let row_first_id = row.jobs.first().map(|j| j.id.clone()).unwrap_or_default();
            let row_key_id = row.key.clone();
            let row_label = row.label.clone();
            let is_wgt_row = row.is_wgt;
            let first_icon = row.jobs.first().map(job_icon_name).unwrap_or("layers");
            let lane_accent = if row_en_cnt > 0 {
                t.primary
            } else {
                t.border.opacity(0.5)
            };

            let row_hdr = h_flex()
                .w(px(ROW_HDR_W))
                .flex_shrink_0()
                .items_stretch()
                .border_r_1()
                .border_color(t.border.opacity(0.65))
                .child(
                    v_flex()
                        .py_2()
                        .pl_1p5()
                        .flex_shrink_0()
                        .child(div().w(px(3.)).flex_1().rounded_full().bg(lane_accent)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .px_2p5()
                        .py_2p5()
                        .gap_1()
                        .justify_center()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "matrix-row-chk-wrap-{row_key_id}"
                                        )))
                                        .flex_shrink_0()
                                        .tooltip(|w, cx| {
                                            Tooltip::new("一键启用或禁用本服务泳道全部节点")
                                                .build(w, cx)
                                        })
                                        .child(
                                            Checkbox::new(SharedString::from(format!(
                                                "matrix-row-chk-{row_key_id}"
                                            )))
                                            .checked(all_enabled)
                                            .disabled(busy)
                                            .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                                let mut n = 0usize;
                                                if let Some(o) = &mut v.ops
                                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                                {
                                                    if let Some(ref gk) = row_gk {
                                                        n = cicd_v2::set_group_enabled(
                                                            &mut p.jobs,
                                                            gk,
                                                            *val,
                                                        );
                                                    } else {
                                                        n = cicd_v2::set_job_enabled_smart(
                                                            &mut p.jobs,
                                                            &row_first_id,
                                                            *val,
                                                            false,
                                                        )
                                                        .len()
                                                            + 1;
                                                    }
                                                }
                                                v.persist_cicd_config_v2(
                                                    &format!(
                                                        "已{}服务「{}」({n} 节点)",
                                                        if *val { "启用" } else { "禁用" },
                                                        row_label
                                                    ),
                                                    cx,
                                                );
                                            })),
                                        ),
                                )
                                .child(
                                    shell::icon(first_icon)
                                        .size(px(13.))
                                        .flex_shrink_0()
                                        .text_color(if row_en_cnt > 0 {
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
                                        .child(row.label.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .font_features(shell::tabular_figures())
                                        .text_color(t.muted_foreground)
                                        .child(format!("{row_en_cnt}/{row_tot_cnt}")),
                                ),
                        )
                        .when_some(row.source_hint.as_ref(), |v, hint| {
                            let full_hint = hint.clone();
                            v.child(
                                h_flex().w_full().min_w_0().child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "matrix-row-src-{row_key_id}"
                                        )))
                                        .max_w_full()
                                        .truncate()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(t.muted.opacity(0.45))
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .text_color(t.muted_foreground)
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(full_hint.clone()).build(w, cx)
                                        })
                                        .child(hint.clone()),
                                ),
                            )
                        }),
                );

            let col_has_enabled: Vec<bool> = display_cols
                .iter()
                .enumerate()
                .map(|(ci, col)| {
                    row.jobs.iter().any(|j| {
                        j.enabled
                            && if !has_stages {
                                wave_of_job.get(&j.id).copied().unwrap_or(0) == ci
                            } else if col.id == "__unassigned" {
                                j.stage_id
                                    .as_deref()
                                    .is_none_or(|sid| !stage_id_set.contains(sid))
                            } else {
                                j.stage_id.as_deref() == Some(col.id.as_str())
                            }
                    })
                })
                .collect();

            let mut cells: Vec<AnyElement> = Vec::new();
            for (ci, col) in display_cols.iter().enumerate() {
                let cell_jobs: Vec<&JobSpec> = row
                    .jobs
                    .iter()
                    .filter(|j| {
                        if !has_stages {
                            wave_of_job.get(&j.id).copied().unwrap_or(0) == ci
                        } else if col.id == "__unassigned" {
                            j.stage_id
                                .as_deref()
                                .is_none_or(|sid| !stage_id_set.contains(sid))
                        } else {
                            j.stage_id.as_deref() == Some(col.id.as_str())
                        }
                    })
                    .collect();
                let is_drop_stage = has_stages && col.id != "__unassigned";
                let is_barrier = barrier_flags.get(ci).copied().unwrap_or(false);
                let drop_stage_id = col.id.clone();
                let cell_id = SharedString::from(format!("matrix-cell-{}-{}", row.key, col.id));

                // 阶段间横向流程连接器（前后列均有启用节点时高亮）。
                if ci > 0 {
                    let prev_en = col_has_enabled.get(ci - 1).copied().unwrap_or(false);
                    let cur_en = col_has_enabled.get(ci).copied().unwrap_or(false);
                    let conn_col = if prev_en && cur_en {
                        t.primary.opacity(0.75)
                    } else {
                        t.border.opacity(0.45)
                    };
                    cells.push(
                        div()
                            .w(px(CONN_W))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(is_barrier, |c| {
                                c.child(
                                    h_flex()
                                        .gap(px(1.))
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(2.))
                                                .h(px(24.))
                                                .rounded_full()
                                                .bg(t.warning.opacity(0.7)),
                                        )
                                        .child(
                                            shell::icon("chevron-right")
                                                .size(px(11.))
                                                .text_color(conn_col),
                                        ),
                                )
                            })
                            .when(!is_barrier, |c| {
                                c.child(
                                    shell::icon("arrow-right")
                                        .size(px(11.))
                                        .text_color(conn_col),
                                )
                            })
                            .into_any_element(),
                    );
                } else {
                    cells.push(div().w(px(10.)).flex_shrink_0().into_any_element());
                }

                let mut cell_box = v_flex()
                    .id(cell_id)
                    .flex_1()
                    .min_w(px(STAGE_MIN_W))
                    .min_h(px(72.))
                    .py_2()
                    .px_1()
                    .gap_1p5()
                    .justify_center()
                    .rounded(px(6.))
                    .when(is_drop_stage && !busy, |b| {
                        let d_sid = drop_stage_id.clone();
                        b.drag_over::<DraggedMatrixJob>(|style, _, _, cx| {
                            style
                                .border_1()
                                .border_color(cx.theme().primary)
                                .bg(cx.theme().primary.opacity(0.08))
                        })
                        .on_drop(cx.listener(
                            move |v, drag: &DraggedMatrixJob, _, cx| {
                                let mut err_msg = None;
                                let mut unchanged = false;
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                {
                                    if p.jobs.iter().any(|j| {
                                        j.id == drag.job_id
                                            && j.stage_id.as_deref() == Some(d_sid.as_str())
                                    }) {
                                        unchanged = true;
                                    } else if let Err(e) = cicd_v2::move_job_to_stage(
                                        &p.stages,
                                        &mut p.jobs,
                                        &drag.job_id,
                                        Some(d_sid.clone()),
                                        None,
                                    ) {
                                        err_msg =
                                            Some(format!("无法移动节点到该阶段：{}", e.message));
                                    }
                                }
                                if unchanged {
                                    return;
                                }
                                if let Some(msg) = err_msg {
                                    v.error = Some(msg);
                                    cx.notify();
                                } else {
                                    v.persist_cicd_config_v2("已移动节点阶段列并刷新矩阵", cx);
                                }
                            },
                        ))
                    });

                if cell_jobs.is_empty() {
                    let can_quick_add = is_drop_stage && !busy;
                    let q_stage = col.clone();
                    let q_gk = row.group_key.clone().unwrap_or_else(|| row.key.clone());
                    let q_row_label = row.label.clone();
                    let q_row_label_add = row.label.clone();
                    let q_repo = row
                        .jobs
                        .iter()
                        .find_map(|j| j.repo_binding.as_ref().map(|b| b.repo_rel.clone()));
                    let q_build_job_id = row
                        .jobs
                        .iter()
                        .find(|j| {
                            !j.artifacts.is_empty()
                                || j.steps.iter().any(|s| {
                                    matches!(
                                        s.kind,
                                        StepKind::Command(_) | StepKind::ArtifactVerify(_)
                                    )
                                })
                        })
                        .map(|j| j.id.clone());
                    let q_upstream_id = display_cols[..ci].iter().rev().find_map(|prev_col| {
                        row.jobs
                            .iter()
                            .find(|j| j.stage_id.as_deref() == Some(prev_col.id.as_str()))
                            .map(|j| j.id.clone())
                    });
                    cell_box = cell_box.child(
                        div()
                            .id(SharedString::from(format!(
                                "matrix-empty-{}-{}",
                                row.key, col.id
                            )))
                            .w_full()
                            .min_h(px(56.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_dashed()
                            .border_color(t.border.opacity(0.24))
                            .when(can_quick_add, |d| {
                                d.cursor_pointer()
                                    .hover(|s| {
                                        s.border_color(t.primary.opacity(0.55))
                                            .bg(t.primary.opacity(0.05))
                                    })
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(format!("在此阶段为「{q_row_label}」添加节点"))
                                            .build(w, cx)
                                    })
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        let tpl = infer_cell_template(&q_stage, is_wgt_row);
                                        v.add_matrix_cell_job(
                                            tpl,
                                            &q_stage.id,
                                            &q_gk,
                                            &q_row_label_add,
                                            q_repo.as_deref(),
                                            q_upstream_id.as_deref(),
                                            q_build_job_id.as_deref(),
                                            cx,
                                        );
                                    }))
                                    .child(
                                        shell::icon("plus")
                                            .size(px(12.))
                                            .text_color(t.muted_foreground.opacity(0.28)),
                                    )
                            }),
                    );
                } else {
                    for job in cell_jobs {
                        let is_sel = selected_id == Some(job.id.as_str());
                        let is_up = upstream_ids.contains(&job.id);
                        let is_down = downstream_ids.contains(&job.id);
                        let jid_sel = job.id.clone();
                        let jid_chk = job.id.clone();
                        let step_cnt = job.steps.iter().filter(|s| s.enabled).count();
                        let tot_steps = job.steps.len();
                        let (role_lbl, role_tone) = job_role_badge(job);
                        let role_accent = job_role_accent(role_tone, cx);
                        let display_name = compact_job_display_name(&job.name, &row.label);
                        let has_bump_push = job.steps.iter().any(|s| {
                            s.enabled
                                && matches!(&s.kind, StepKind::VersionBump(v) if v.auto_commit_push)
                        });
                        let extra_dep_cnt = job
                            .needs
                            .iter()
                            .filter(|d| !row.jobs.iter().any(|rj| rj.id == d.job_id))
                            .count();
                        let tip_text = {
                            let mut parts = vec![
                                format!("{} ({})", job.name, job.id),
                                format!("阶段角色：{role_lbl} · 启用步骤 {step_cnt}/{tot_steps}"),
                            ];
                            if !job.needs.is_empty() {
                                let deps: Vec<&str> =
                                    job.needs.iter().map(|d| d.job_id.as_str()).collect();
                                parts.push(format!("显式依赖：{}", deps.join("、")));
                            }
                            if let Some(ref grp) = job.resource_group {
                                parts.push(format!("互斥锁：{grp}"));
                            }
                            parts.join("\n")
                        };
                        let drag_payload = DraggedMatrixJob {
                            job_id: job.id.clone(),
                        };
                        let drag_name = job.name.clone();
                        cell_box = cell_box.child(
                            h_flex()
                                .id(SharedString::from(format!("matrix-job-{}", job.id)))
                                .w_full()
                                .items_stretch()
                                .overflow_hidden()
                                .rounded(px(7.))
                                .border_1()
                                .border_color(if is_sel {
                                    t.primary
                                } else if is_up || is_down {
                                    t.info.opacity(0.75)
                                } else {
                                    t.border.opacity(0.85)
                                })
                                .bg(if !job.enabled {
                                    t.muted.opacity(0.4)
                                } else if is_sel {
                                    t.list_active
                                } else {
                                    t.popover
                                })
                                .when(!job.enabled, |el| el.opacity(0.7))
                                .cursor_pointer()
                                .hover(|s| s.border_color(t.primary.opacity(0.65)))
                                .tooltip(move |w, cx| Tooltip::new(tip_text.clone()).build(w, cx))
                                .when(is_drop_stage && !busy, |el| {
                                    el.on_drag(drag_payload, move |_, _, _, cx| {
                                        let nm = drag_name.clone();
                                        cx.new(|_| DraggedMatrixJobPreview {
                                            name: nm,
                                            role: role_lbl,
                                        })
                                    })
                                })
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(o) = &mut v.ops {
                                        o.cicd.selected_edge = None;
                                        o.cicd.selected_job_id = Some(jid_sel.clone());
                                        o.cicd.inspector_collapsed = false;
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    v_flex()
                                        .py_1p5()
                                        .pl_1p5()
                                        .flex_shrink_0()
                                        .child(
                                            div().w(px(3.)).flex_1().rounded_full().bg(role_accent),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .px_2()
                                        .py_1p5()
                                        .gap_1p5()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            |_, _, cx| cx.stop_propagation(),
                                                        )
                                                        .child(
                                                            Checkbox::new(SharedString::from(
                                                                format!("matrix-en-{}", job.id),
                                                            ))
                                                            .checked(job.enabled)
                                                            .disabled(busy)
                                                            .on_click(cx.listener(
                                                                move |v, val: &bool, _, cx| {
                                                                    let mut linked = 0usize;
                                                                    if let Some(o) = &mut v.ops {
                                                                        let smart = o
                                                                            .cicd
                                                                            .smart_link_select;
                                                                        if let Some(p) = o
                                                                            .cicd
                                                                            .active_pipeline_mut()
                                                                        {
                                                                            linked = cicd_v2::set_job_enabled_smart(
                                                                                &mut p.jobs,
                                                                                &jid_chk,
                                                                                *val,
                                                                                smart,
                                                                            )
                                                                            .len();
                                                                        }
                                                                    }
                                                                    let msg = if linked > 0 {
                                                                        format!(
                                                                            "已更新节点启用状态（联动 {linked} 个关联节点）"
                                                                        )
                                                                    } else {
                                                                        "已更新节点启用状态".into()
                                                                    };
                                                                    v.persist_cicd_config_v2(
                                                                        &msg, cx,
                                                                    );
                                                                },
                                                            )),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(display_name),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(ts.micro)
                                                        .font_family(t.mono_font_family.clone())
                                                        .font_features(shell::tabular_figures())
                                                        .text_color(t.muted_foreground)
                                                        .child(format!("{step_cnt}/{tot_steps} 步")),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_1()
                                                .items_center()
                                                .child(shell::badge(role_lbl, role_tone, cx))
                                                .when(is_up, |r| {
                                                    r.child(shell::badge(
                                                        "上游",
                                                        shell::Tone::Primary,
                                                        cx,
                                                    ))
                                                })
                                                .when(is_down, |r| {
                                                    r.child(shell::badge(
                                                        "下游",
                                                        shell::Tone::Primary,
                                                        cx,
                                                    ))
                                                })
                                                .when(extra_dep_cnt > 0, |r| {
                                                    r.child(shell::badge(
                                                        format!("+{extra_dep_cnt} 跨行"),
                                                        shell::Tone::Neutral,
                                                        cx,
                                                    ))
                                                })
                                                .when(has_bump_push, |r| {
                                                    r.child(shell::badge(
                                                        "含推送",
                                                        shell::Tone::Warning,
                                                        cx,
                                                    ))
                                                })
                                                .when_some(job.resource_group.as_ref(), |r, grp| {
                                                    r.child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(ts.micro)
                                                            .font_family(t.mono_font_family.clone())
                                                            .text_color(t.warning)
                                                            .child(format!("锁:{grp}")),
                                                    )
                                                }),
                                        ),
                                ),
                        );
                    }
                }
                cells.push(cell_box.into_any_element());
            }

            swimlane_rows.push(
                h_flex()
                    .w_full()
                    .pr_2()
                    .items_stretch()
                    .overflow_hidden()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if row_en_cnt > 0 {
                        t.border
                    } else {
                        t.border.opacity(0.55)
                    })
                    .bg(if row_en_cnt > 0 {
                        t.background.opacity(0.92)
                    } else {
                        t.muted.opacity(0.22)
                    })
                    .hover(|s| s.border_color(t.primary.opacity(0.35)))
                    .child(row_hdr)
                    .children(cells),
            );
        }

        let legend_dot = |color: Hsla, label: &'static str| -> Div {
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(
                    div()
                        .text_size(ts.caption)
                        .text_color(t.muted_foreground)
                        .child(label),
                )
        };
        let legend_bar = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(t.border.opacity(0.6))
            .bg(t.background.opacity(0.72))
            .child(legend_dot(t.primary, "构建 / 上传"))
            .child(legend_dot(t.success, "部署 / 发布"))
            .child(legend_dot(t.warning, "审批 / 复合"))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(div().w(px(2.)).h(px(10.)).rounded_full().bg(t.warning))
                    .child(
                        div()
                            .text_size(ts.caption)
                            .text_color(t.muted_foreground)
                            .child("同步栅栏"),
                    ),
            )
            .child(div().flex_1().min_w_0())
            .child(
                div()
                    .flex_shrink_0()
                    .truncate()
                    .text_size(ts.caption)
                    .text_color(t.muted_foreground)
                    .child("拖拽卡片跨列 · 点击选节点查看上下游依赖"),
            );

        let matrix_body: AnyElement = if jobs.is_empty() {
            div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .child(shell::empty(
                    "layout-grid",
                    "当前流水线暂无服务泳道节点",
                    "点击左上角「添加节点」选择模板，或前往「配置 → 模板与脚本」一键探测仓库。",
                    cx,
                ))
                .into_any_element()
        } else {
            div()
                .id("matrix-x-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_h_0()
                .overflow_x_scroll()
                .bg(t.muted.opacity(0.06))
                .child(
                    v_flex()
                        .flex_1()
                        .w_full()
                        .min_w(px(content_min_w))
                        .min_h_0()
                        .child(div().flex_shrink_0().px_3().pt_3().pb_2().child(header_row))
                        .child(
                            v_flex()
                                .id("matrix-y-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .px_3()
                                .pb_3()
                                .gap_2()
                                .children(swimlane_rows),
                        ),
                )
                .into_any_element()
        };

        v_flex()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .child(toolbar)
            .when_some(upgrade_banner, |v, b| v.child(b))
            .child(matrix_body)
            .when(!jobs.is_empty(), |v| v.child(legend_bar))
    }

    /// 执行一键升级当前流水线为方案 C 4 列并行矩阵并持久化。
    pub(super) fn run_upgrade_to_matrix_stages(&mut self, cx: &mut Context<Self>) {
        let mut changed = 0usize;
        if let Some(o) = &mut self.ops
            && let Some(p) = o.cicd.active_pipeline_mut()
        {
            changed = cicd_v2::upgrade_pipeline_to_matrix_stages(p);
            o.cicd.studio_pan = (0.0, 0.0);
            o.cicd.studio_layout = StudioLayoutMode::Matrix;
        }
        let msg = if changed > 0 {
            format!("已升级为方案 C 4 列并行矩阵（更新 {changed} 项编排与阶段栅栏）")
        } else {
            "当前流水线已是标准 4 列并行矩阵".into()
        };
        self.persist_cicd_config_v2(&msg, cx);
    }

    /// 在矩阵空格子快捷添加一个绑定到当前 `(stage_id, group_key)` 的节点并自动关联同行最近上游。
    #[allow(clippy::too_many_arguments)]
    fn add_matrix_cell_job(
        &mut self,
        tpl: JobTemplateKind,
        stage_id: &str,
        group_key: &str,
        row_label: &str,
        repo_rel: Option<&str>,
        upstream_id: Option<&str>,
        build_job_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(o) = &mut self.ops else { return };
        let ssh_conn_id = o
            .cicd
            .current_env_v2()
            .and_then(|e| e.first_ssh())
            .map(|(c, _)| c.id.clone())
            .unwrap_or_else(|| "ssh-default".into());
        let http_conn_id = o
            .cicd
            .current_env_v2()
            .and_then(|e| e.first_http_api())
            .map(|(c, _)| c.id.clone())
            .unwrap_or_else(|| "api-default".into());
        let Some(pipe) = o.cicd.active_pipeline_mut() else {
            return;
        };
        let (suffix, role_label) = match tpl {
            JobTemplateKind::SshUploadOnly => ("upload", "上传"),
            JobTemplateKind::RemoteSshDeploy => ("deploy", "远端部署"),
            JobTemplateKind::UniAppWgtBuild => ("wgt-build", "打包"),
            JobTemplateKind::UniAppWgtPublish => ("wgt-publish", "发布"),
            JobTemplateKind::ApprovalGate => ("approve", "审批"),
            _ => (stage_id, tpl.label()),
        };
        let job_id = next_unique_job_id(pipe, &format!("{group_key}-{suffix}"));
        let bound_repo = if matches!(
            tpl,
            JobTemplateKind::RemoteSshDeploy
                | JobTemplateKind::SshUploadOnly
                | JobTemplateKind::UniAppWgtPublish
                | JobTemplateKind::ApprovalGate
        ) {
            None
        } else {
            repo_rel
        };
        let mut job = build_job_from_template(
            tpl,
            &job_id,
            &format!("{row_label} · {role_label}"),
            bound_repo,
            &ssh_conn_id,
            &http_conn_id,
        );
        job.stage_id = Some(stage_id.to_owned());
        job.group_key = Some(group_key.to_owned());
        if tpl == JobTemplateKind::RemoteSshDeploy && stage_id == "deploy-backend" {
            job.lane_id = Some("deploy-backend".into());
        }
        job.enabled = true;
        if let Some(up_id) = upstream_id {
            job.needs.push(JobDependency {
                job_id: up_id.to_owned(),
                trigger: DependencyTrigger::OnSuccess,
            });
            // 自动将模板占位引用替换为同行真实上游 ID。
            for st in &mut job.steps {
                match &mut st.kind {
                    StepKind::SshUpload(u) if u.local_path.contains("<upstream-build>") => {
                        u.local_path = u.local_path.replace("<upstream-build>", up_id);
                    }
                    StepKind::SshExec(sx) if sx.remote_staged_path.contains("<upstream-build>") => {
                        sx.remote_staged_path =
                            sx.remote_staged_path.replace("<upstream-build>", up_id);
                    }
                    StepKind::HttpRequest(req) => {
                        if let Some(ref mut body) = req.body_json {
                            *body = body.replace("<upstream-wgt-build>", up_id);
                        }
                        for mf in &mut req.multipart_files {
                            mf.path = mf.path.replace("<upstream-wgt-build>", up_id);
                        }
                    }
                    _ => {}
                }
            }
        }
        if tpl == JobTemplateKind::RemoteSshDeploy
            && let Some(bid) = build_job_id
        {
            for st in &mut job.steps {
                if let StepKind::SshExec(ref mut sx) = st.kind
                    && sx.fallback_local_path.is_none()
                {
                    sx.fallback_local_path =
                        Some(format!("${{{{ jobs.{bid}.artifacts.primary.path }}}}"));
                }
            }
        }
        pipe.jobs.push(job);
        cicd_v2::auto_layout_pipeline_with_stages(&pipe.stages, &mut pipe.jobs);
        o.cicd.selected_edge = None;
        o.cicd.selected_job_id = Some(job_id.clone());
        o.cicd.inspector_collapsed = false;
        o.cicd.inspector_tab = 1;
        self.persist_cicd_config_v2(&format!("已在阶段列添加节点 {job_id}"), cx);
    }

    /// 移动阶段列左右顺序。
    fn move_stage_column(&mut self, stage_id: &str, delta: i32, cx: &mut Context<Self>) {
        let mut err_msg = None;
        if let Some(o) = &mut self.ops
            && let Some(p) = o.cicd.active_pipeline_mut()
        {
            let mut cols = cicd_v2::ordered_stages(&p.stages);
            if let Some(pos) = cols.iter().position(|s| s.id == stage_id) {
                let target = if delta < 0 {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(cols.len().saturating_sub(1))
                };
                if target != pos {
                    cols.swap(pos, target);
                    for (i, s) in cols.iter_mut().enumerate() {
                        s.order = i as i32;
                    }
                    if let Err(e) = cicd_v2::validate_pipeline_dag(&cols, &p.jobs) {
                        err_msg = Some(format!("移动阶段列会触发循环依赖：{}", e.message));
                    } else {
                        p.stages = cols;
                        cicd_v2::auto_layout_pipeline_with_stages(&p.stages, &mut p.jobs);
                    }
                }
            }
        }
        if let Some(msg) = err_msg {
            self.error = Some(msg);
            cx.notify();
        } else {
            self.persist_cicd_config_v2("已调整阶段列顺序", cx);
        }
    }

    /// 删除空的阶段列。
    fn delete_empty_stage_column(&mut self, stage_id: &str, cx: &mut Context<Self>) {
        if let Some(o) = &mut self.ops
            && let Some(p) = o.cicd.active_pipeline_mut()
        {
            if p.jobs
                .iter()
                .any(|j| j.stage_id.as_deref() == Some(stage_id))
            {
                self.error = Some("请先将该阶段列内的节点移走或删除后再删除阶段列".into());
                cx.notify();
                return;
            }
            p.stages.retain(|s| s.id != stage_id);
            for (i, s) in p.stages.iter_mut().enumerate() {
                s.order = i as i32;
            }
            cicd_v2::auto_layout_pipeline_with_stages(&p.stages, &mut p.jobs);
        }
        self.persist_cicd_config_v2("已删除阶段列", cx);
    }

    /// 弹窗：新增矩阵阶段列。
    pub(super) fn open_add_stage_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let name_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 5. 冒烟校验"));
        let barrier_cell = std::rc::Rc::new(std::cell::Cell::new(true));
        let owner = cx.weak_entity();
        let o_chk = owner.clone();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let ni = name_in.clone();
            let (b_sw, b_ok) = (barrier_cell.clone(), barrier_cell.clone());
            let o = owner.clone();
            let oc = o_chk.clone();
            dialog
                .title("添加阶段列")
                .description("新增一个纵向阶段列；可按需开启列级同步栅栏（等待前面全部列成功）。")
                .width(px(460.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xs().child("阶段名称"))
                                .child(Input::new(&name_in).small()),
                        )
                        .child(
                            Checkbox::new("stage-add-barrier")
                                .label("开启同步栅栏（等待前面各列全部成功后再执行本列）")
                                .checked(barrier_cell.get())
                                .on_click(move |on: &bool, w, cx| {
                                    b_sw.set(*on);
                                    let _ = oc.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("stage-add-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("stage-add-ok")
                                .small()
                                .primary()
                                .label("添加")
                                .on_click(move |_, w, cx| {
                                    let name = ni.read(cx).value().trim().to_owned();
                                    if name.is_empty() {
                                        return;
                                    }
                                    let barrier = b_ok.get();
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                        {
                                            let id = next_unique_stage_id(p, &name);
                                            let order = p
                                                .stages
                                                .iter()
                                                .map(|s| s.order)
                                                .max()
                                                .map_or(0, |m| m + 1);
                                            p.stages.push(cicd_v2::StageSpec {
                                                id,
                                                name,
                                                order,
                                                barrier,
                                            });
                                        }
                                        v.persist_cicd_config_v2("已新增阶段列", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：重命名阶段列。
    fn open_rename_stage_dialog(
        &self,
        stage_id: String,
        cur_name: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(cur_name));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let ni = name_in.clone();
            let o = owner.clone();
            let sid = stage_id.clone();
            dialog
                .title("重命名阶段列")
                .width(px(420.))
                .child(Input::new(&name_in).small())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("stage-rn-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("stage-rn-ok")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let next = ni.read(cx).value().trim().to_owned();
                                    if next.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                            && let Some(st) =
                                                p.stages.iter_mut().find(|s| s.id == sid)
                                        {
                                            st.name = next;
                                        }
                                        v.persist_cicd_config_v2("已重命名阶段列", cx);
                                    });
                                }),
                        ),
                )
        });
    }
}
