//! 可视化 DAG「编排」工作台（Pipeline Studio）：
//! 左/中为可拖拽、可端口连线的 DAG 画布，右侧为节点/连线/流水线属性检查器。
//! 本视图严禁显示任何运行日志面板（运行态势与日志统一在「战情」视图承载）。

mod canvas;
mod inspector;
mod matrix;

use super::*;

/// DAG 节点卡片标准逻辑尺寸（画布未缩放单位）。
pub(super) const NODE_W: f32 = 236.0;
pub(super) const NODE_H: f32 = 94.0;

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

impl WorkspacePreview {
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
            396.0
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
