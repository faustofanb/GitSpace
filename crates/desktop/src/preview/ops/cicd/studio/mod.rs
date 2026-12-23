//! 可视化 DAG「编排」工作台（Pipeline Studio）：
//! 左/中为可拖拽、可端口连线的 DAG 画布，右侧为节点/连线/流水线属性检查器。
//! 本视图严禁显示任何运行日志面板（运行态势与日志统一在「战情」视图承载）。

mod canvas;
mod inspector;
mod matrix;

use super::*;

/// DAG 节点卡片标准逻辑尺寸（画布未缩放单位）。
pub(super) const NODE_W: f32 = 240.0;
pub(super) const NODE_H: f32 = 98.0;

/// 生成不冲突的节点 ID（基于模板前缀与当前流水线已有节点）。
pub(super) fn next_unique_job_id(pipe: &PipelineSpec, base: &str) -> String {
    let clean: String = base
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
    let stem = if clean.trim_matches('-').is_empty() {
        "job"
    } else {
        clean.trim_matches('-')
    };
    if !pipe.jobs.iter().any(|j| j.id == stem) {
        return stem.to_owned();
    }
    for i in 2..999 {
        let cand = format!("{stem}-{i}");
        if !pipe.jobs.iter().any(|j| j.id == cand) {
            return cand;
        }
    }
    format!("{stem}-new")
}

/// 生成不冲突的步骤 ID。
pub(super) fn next_unique_step_id(job: &JobSpec, base: &str) -> String {
    if !job.steps.iter().any(|s| s.id == base) {
        return base.to_owned();
    }
    for i in 2..999 {
        let cand = format!("{base}-{i}");
        if !job.steps.iter().any(|s| s.id == cand) {
            return cand;
        }
    }
    format!("{base}-new")
}

/// 为缺少坐标的节点分配默认位置。
pub(super) fn effective_node_pos(job: &JobSpec, fallback_idx: usize) -> (f32, f32) {
    if let Some(p) = job.ui_pos {
        (p.x, p.y)
    } else {
        let col = (fallback_idx % 3) as f32;
        let row = (fallback_idx / 3) as f32;
        (48.0 + col * 290.0, 44.0 + row * 124.0)
    }
}

/// 判断节点类型图标名称（严格使用线性 SVG 图标名）。
pub(super) fn job_icon_name(job: &JobSpec) -> &'static str {
    if job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::ApprovalGate(_)))
    {
        return "shield-check";
    }
    if job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::ArchivePack(ref p) if p.format == cicd_v2::ArchiveFormat::Wgt))
    {
        return "package";
    }
    if job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::HttpRequest(_)))
        && job.repo_binding.is_none()
    {
        return "globe";
    }
    if job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::Command(ref c) if c.argv.first().is_some_and(|a| a.contains("mvn") || a.contains("gradle"))))
    {
        return "server";
    }
    if job.repo_binding.is_some() {
        "layers"
    } else {
        "cpu"
    }
}

/// 推导节点在细粒度编排画布上的阶段角色标签与语义色调。
pub(super) fn job_role_badge(job: &JobSpec) -> (&'static str, shell::Tone) {
    let has_cmd = job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::Command(_)));
    let has_wgt = job.steps.iter().any(|s| {
        matches!(s.kind, StepKind::ArchivePack(ref p) if p.format == cicd_v2::ArchiveFormat::Wgt)
    });
    let has_upload = job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::SshUpload(_)));
    let has_exec = job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::SshExec(_)));
    let has_http = job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::HttpRequest(_)));
    let has_gate = job
        .steps
        .iter()
        .any(|s| matches!(s.kind, StepKind::ApprovalGate(_)));

    if has_gate {
        ("审批闸门", shell::Tone::Warning)
    } else if has_wgt && has_http {
        ("WGT 复合", shell::Tone::Warning)
    } else if has_wgt {
        ("WGT 打包", shell::Tone::Primary)
    } else if has_http && !has_cmd && job.repo_binding.is_none() {
        if job.lane_id.as_deref().is_some_and(|l| l.contains("wgt")) {
            ("WGT 发布", shell::Tone::Success)
        } else {
            ("HTTP 发布", shell::Tone::Success)
        }
    } else if has_cmd && has_upload && has_exec {
        ("复合节点", shell::Tone::Warning)
    } else if has_cmd && has_upload {
        ("构建上传", shell::Tone::Primary)
    } else if has_upload && !has_cmd && !has_exec {
        ("独立上传", shell::Tone::Neutral)
    } else if has_exec && !has_cmd {
        ("远端部署", shell::Tone::Success)
    } else if has_cmd {
        ("仅构建", shell::Tone::Primary)
    } else {
        ("自定义", shell::Tone::Neutral)
    }
}

/// 根据阶段角色语义色调返回节点左侧色条与高亮使用的强调色。
pub(super) fn job_role_accent(tone: shell::Tone, cx: &App) -> Hsla {
    let t = cx.theme();
    match tone {
        shell::Tone::Primary => t.primary,
        shell::Tone::Success => t.success,
        shell::Tone::Warning => t.warning,
        shell::Tone::Danger => t.danger,
        shell::Tone::Neutral => t.muted_foreground.opacity(0.6),
    }
}

/// 剥离矩阵行内重复的服务名前缀（如 `网关 · 构建` → `构建`），减少小卡片截断。
pub(super) fn compact_job_display_name(job_name: &str, row_label: &str) -> String {
    let prefix = format!("{row_label} · ");
    if let Some(rest) = job_name.strip_prefix(&prefix) {
        let trimmed = rest.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    job_name.to_owned()
}

/// 构建共享的环境就绪状态胶囊（点击跳转配置中心）。
pub(super) fn render_env_ready_pill(
    state: &CicdState,
    cx: &mut Context<WorkspacePreview>,
) -> impl IntoElement + use<> {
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
}

impl WorkspacePreview {
    /// 渲染矩阵与图谱共享的紧凑双区工具栏（左区主动作可横向滚动，右区状态与折叠常驻不溢出）。
    pub(super) fn render_studio_toolbar(
        &self,
        ops: &Ops,
        dag_ok: bool,
        dag_badge_label: String,
        dag_tooltip: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = &ops.cicd;
        let busy = state.running;
        let ts = crate::themes::type_scale(cx);
        let (border_c, muted_bg, muted_fg) = {
            let t = cx.theme();
            (t.border, t.muted.opacity(0.14), t.muted_foreground)
        };
        let pipe = state.active_pipeline();
        let jobs = pipe.map(|p| p.jobs.as_slice()).unwrap_or(&[]);
        let enabled_cnt = jobs.iter().filter(|j| j.enabled).count();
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
        let auto_lock_cnt = jobs
            .iter()
            .filter(|j| {
                j.resource_group
                    .as_deref()
                    .is_some_and(cicd_v2::is_auto_default_resource_group)
            })
            .count();
        let mut comp_groups: BTreeMap<String, (String, usize, usize)> = BTreeMap::new();
        for j in jobs {
            if let Some(gk) = j
                .group_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let entry = comp_groups.entry(gk.to_owned()).or_insert_with(|| {
                    let base = j.name.split(" · ").next().unwrap_or(&j.name).to_owned();
                    (base, 0, 0)
                });
                if j.enabled {
                    entry.1 += 1;
                }
                entry.2 += 1;
            }
        }
        let comp_list: Vec<(String, String, usize, usize)> = comp_groups
            .into_iter()
            .map(|(k, (lbl, en, tot))| (k, lbl, en, tot))
            .collect();
        let has_groups = !ops.groups.is_empty();
        let smart_link = state.smart_link_select;
        let inspector_collapsed = state.inspector_collapsed;
        let jobs_empty = jobs.is_empty();
        let jobs_len = jobs.len();
        let is_matrix = state.studio_layout == StudioLayoutMode::Matrix;

        let owner_layout = cx.weak_entity();
        let owner_add = cx.weak_entity();
        let owner_batch = cx.weak_entity();
        let owner_tools = cx.weak_entity();
        let env_ready_pill = render_env_ready_pill(state, cx);

        let left_area = h_flex()
            .id("studio-toolbar-left")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_1p5()
            .items_center()
            .child(matrix::studio_layout_switcher(
                state.studio_layout,
                owner_layout,
            ))
            .child(shell::divider_v(cx))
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
            .when(is_matrix, |row| {
                row.child(
                    Button::new("studio-add-stage")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("columns-3").size(px(11.)))
                        .label("添加阶段")
                        .tooltip("新增一个可配置同步栅栏的矩阵阶段列")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.open_add_stage_dialog(w, cx))),
                )
            })
            .when(!is_matrix, |row| {
                row.child(
                    Button::new("studio-auto-layout")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("git-merge").size(px(11.)))
                        .label("自动整理")
                        .tooltip("按阶段列或 DAG 拓扑深度自动排列全部节点位置")
                        .disabled(busy || jobs_empty)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops
                                && let Some(pipe) = o.cicd.active_pipeline_mut()
                            {
                                cicd_v2::auto_layout_pipeline_with_stages(
                                    &pipe.stages,
                                    &mut pipe.jobs,
                                );
                                o.cicd.studio_pan = (0.0, 0.0);
                            }
                            v.persist_cicd_config_v2("已自动整理 DAG 节点布局", cx);
                        })),
                )
            })
            .child(
                Button::new("studio-smart-link")
                    .xsmall()
                    .when(smart_link, |b| b.primary())
                    .when(!smart_link, |b| b.ghost())
                    .icon(shell::icon("link-2").size(px(11.)))
                    .label("联动")
                    .tooltip("智能联动：勾选下游节点自动启用同组件上游，取消时回收闲置上游")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.smart_link_select = !o.cicd.smart_link_select;
                            let on = o.cicd.smart_link_select;
                            v.receipt = Some(if on {
                                "已开启智能联动勾选".into()
                            } else {
                                "已切换为完全独立勾选".into()
                            });
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("studio-batch-menu")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("list-checks").size(px(11.)))
                    .label("批量")
                    .tooltip("批量勾选节点、按组件切换或统一源码来源")
                    .disabled(busy)
                    .dropdown_menu(move |mut menu, _, _| {
                        let (o_all, o_none, o_pri, o_req) = (
                            owner_batch.clone(),
                            owner_batch.clone(),
                            owner_batch.clone(),
                            owner_batch.clone(),
                        );
                        menu = menu
                            .label("节点勾选")
                            .item(
                                PopupMenuItem::new("全选所有节点")
                                    .disabled(jobs_empty)
                                    .on_click(move |_, _, cx| {
                                        let _ = o_all.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                            {
                                                for j in &mut p.jobs {
                                                    j.enabled = true;
                                                }
                                            }
                                            v.persist_cicd_config_v2("已勾选全部节点", cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("清空所有勾选")
                                    .disabled(jobs_empty)
                                    .on_click(move |_, _, cx| {
                                        let _ = o_none.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                            {
                                                for j in &mut p.jobs {
                                                    j.enabled = false;
                                                }
                                            }
                                            v.persist_cicd_config_v2("已清空节点勾选", cx);
                                        });
                                    }),
                            );
                        if !comp_list.is_empty() {
                            menu = menu.separator().label("按组件切换");
                            for (gk, lbl, en, tot) in &comp_list {
                                let o_c = owner_batch.clone();
                                let key = gk.clone();
                                let next_en = *en < *tot;
                                let txt = format!(
                                    "{} ({en}/{tot}) · {}",
                                    lbl,
                                    if next_en { "全部启用" } else { "全部取消" }
                                );
                                menu = menu.item(PopupMenuItem::new(txt).on_click(
                                    move |_, _, cx| {
                                        let _ = o_c.update(cx, |v, cx| {
                                            let mut changed = 0usize;
                                            if let Some(o) = &mut v.ops
                                                && let Some(pipe) = o.cicd.active_pipeline_mut()
                                            {
                                                changed = cicd_v2::set_group_enabled(
                                                    &mut pipe.jobs,
                                                    &key,
                                                    next_en,
                                                );
                                            }
                                            if changed > 0 {
                                                v.persist_cicd_config_v2(
                                                    &format!(
                                                        "已{}组件「{}」下 {changed} 个节点",
                                                        if next_en { "启用" } else { "禁用" },
                                                        key
                                                    ),
                                                    cx,
                                                );
                                            }
                                        });
                                    },
                                ));
                            }
                        }
                        menu = menu.separator().label("源码来源").item(
                            PopupMenuItem::new("全部切为主检出").on_click(move |_, _, cx| {
                                let _ = o_pri.update(cx, |v, cx| {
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
                                });
                            }),
                        );
                        if has_groups {
                            menu = menu.item(
                                PopupMenuItem::new("对齐当前需求树").on_click(move |_, _, cx| {
                                    let _ = o_req.update(cx, |v, cx| {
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
                                                            || ch
                                                                .repo_root
                                                                .file_name()
                                                                .and_then(|n| n.to_str())
                                                                == Some(repo.as_str())
                                                    })
                                                    .map(|(k, _)| k.clone())
                                                    .unwrap_or_else(|| repo.clone());
                                                o.cicd.sources.insert(
                                                    rel,
                                                    CicdSource::CurrentCheckout {
                                                        path: root.cwd.clone(),
                                                        label: format!(
                                                            "需求树 · {}",
                                                            root.binding.branch
                                                        ),
                                                    },
                                                );
                                            }
                                            cx.notify();
                                        }
                                    });
                                }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("studio-tools-menu")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("wrench").size(px(11.)))
                    .label("工具")
                    .tooltip("矩阵升级、复合节点拆分、串行锁管理与 YAML 导入导出")
                    .dropdown_menu(move |menu, _, _| {
                        let (o0, o1, o2, o3, oy1, oy2, oy3) = (
                            owner_tools.clone(),
                            owner_tools.clone(),
                            owner_tools.clone(),
                            owner_tools.clone(),
                            owner_tools.clone(),
                            owner_tools.clone(),
                            owner_tools.clone(),
                        );
                        menu.label("编排升级与并发优化")
                            .item(
                                PopupMenuItem::new(
                                    "一键升级为 4 列并行矩阵（构建 → 上传 → 后端部署 → 其他端部署）",
                                )
                                .disabled(busy || jobs_empty)
                                .on_click(move |_, _, cx| {
                                    let _ = o0.update(cx, |v, cx| {
                                        v.run_upgrade_to_matrix_stages(cx);
                                    });
                                }),
                            )
                            .item(
                                PopupMenuItem::new(format!(
                                    "一键拆分为 2 段（构建上传 + 远端部署）· {split_2_cnt} 个可拆"
                                ))
                                .disabled(busy || split_2_cnt == 0)
                                .on_click(move |_, _, cx| {
                                    let _ = o1.update(cx, |v, cx| {
                                        let mut n = 0usize;
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                        {
                                            n = cicd_v2::split_pipeline_coarse_jobs(
                                                &mut p.jobs,
                                                cicd_v2::JobSplitMode::BuildUploadAndDeploy,
                                            );
                                            o.cicd.studio_pan = (0.0, 0.0);
                                        }
                                        let msg = if n > 0 {
                                            format!("已将 {n} 个复合节点拆分为 2 段并行 DAG")
                                        } else {
                                            "当前流水线无可拆分的复合节点".into()
                                        };
                                        v.persist_cicd_config_v2(&msg, cx);
                                    });
                                }),
                            )
                            .item(
                                PopupMenuItem::new(format!(
                                    "一键拆分为 3 段（构建 → 上传 → 远端部署）· {split_3_cnt} 个可拆"
                                ))
                                .disabled(busy || split_3_cnt == 0)
                                .on_click(move |_, _, cx| {
                                    let _ = o2.update(cx, |v, cx| {
                                        let mut n = 0usize;
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                        {
                                            n = cicd_v2::split_pipeline_coarse_jobs(
                                                &mut p.jobs,
                                                cicd_v2::JobSplitMode::BuildUploadDeployThreeStage,
                                            );
                                            o.cicd.studio_pan = (0.0, 0.0);
                                        }
                                        let msg = if n > 0 {
                                            format!("已将 {n} 个节点拆分为 3 段细粒度 DAG")
                                        } else {
                                            "当前流水线无可进一步 3 段拆分的节点".into()
                                        };
                                        v.persist_cicd_config_v2(&msg, cx);
                                    });
                                }),
                            )
                            .item(
                                PopupMenuItem::new(format!(
                                    "解除默认主机串行锁 (ssh:*/api:*) · {auto_lock_cnt} 个"
                                ))
                                .disabled(busy || auto_lock_cnt == 0)
                                .on_click(move |_, _, cx| {
                                    let _ = o3.update(cx, |v, cx| {
                                        let mut n = 0usize;
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                        {
                                            n = cicd_v2::clear_default_resource_groups(
                                                &mut p.jobs,
                                            );
                                        }
                                        v.persist_cicd_config_v2(
                                            &format!("已解除 {n} 个默认主机串行锁，改由三池并发控制"),
                                            cx,
                                        );
                                    });
                                }),
                            )
                            .separator()
                            .label("YAML 导入与导出")
                            .item(
                                PopupMenuItem::new("导出到 .gitspace/pipelines/*.yaml")
                                    .icon(shell::menu_icon("download"))
                                    .on_click(move |_, _, cx| {
                                        let _ = oy1
                                            .update(cx, |v, cx| v.export_active_pipeline_yaml(cx));
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("复制流水线 YAML 到剪贴板")
                                    .icon(shell::menu_icon("copy"))
                                    .on_click(move |_, _, cx| {
                                        let _ = oy2.update(cx, |v, cx| {
                                            if let Some(o) = &v.ops
                                                && let Some(p) = o.cicd.active_pipeline()
                                            {
                                                let y = cicd_v2::export_pipeline_yaml(p);
                                                cx.write_to_clipboard(ClipboardItem::new_string(y));
                                                v.receipt =
                                                    Some("已复制无凭据流水线 YAML".into());
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("从 YAML 文件导入流水线…")
                                    .icon(shell::menu_icon("upload"))
                                    .on_click(move |_, w, cx| {
                                        let _ = oy3.update(cx, |v, cx| {
                                            v.import_pipeline_yaml_file(w, cx)
                                        });
                                    }),
                            )
                    }),
            );

        let right_area = h_flex()
            .flex_shrink_0()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ts.caption)
                    .font_features(shell::tabular_figures())
                    .text_color(muted_fg)
                    .child(format!("启用 {enabled_cnt}/{jobs_len}")),
            )
            .child(
                div()
                    .id("studio-dag-check")
                    .flex_shrink_0()
                    .tooltip(move |w, cx| Tooltip::new(dag_tooltip.clone()).build(w, cx))
                    .child(shell::badge(
                        dag_badge_label,
                        if dag_ok {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    )),
            )
            .child(env_ready_pill)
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

        h_flex()
            .id("studio-shared-toolbar")
            .flex_shrink_0()
            .h(px(38.))
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(border_c)
            .bg(muted_bg)
            .child(left_area)
            .child(right_area)
    }

    /// 渲染「编排」视图主体（画布 + 右侧可折叠 Inspector，绝不包含日志）。
    pub(super) fn render_cicd_studio(
        &self,
        ops: &Ops,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &ops.cicd;
        let canvas_pane = match state.studio_layout {
            StudioLayoutMode::Matrix => self.render_matrix_canvas(ops, window, cx),
            StudioLayoutMode::Graph => self.render_dag_canvas(ops, window, cx),
        };
        let inspector_w = if state.inspector_collapsed {
            0.0
        } else {
            364.0
        };
        let mut row = h_flex().flex_1().w_full().min_h_0().overflow_hidden();
        row = row.child(canvas_pane.flex_1().min_w_0());
        if inspector_w > 1.0 {
            let inspector = self.render_studio_inspector(ops, window, cx);
            row = row.child(
                div()
                    .w(px(inspector_w))
                    .h_full()
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .bg(shell::pane_bg(cx))
                    .child(inspector),
            );
        }
        row.into_any_element()
    }
}
