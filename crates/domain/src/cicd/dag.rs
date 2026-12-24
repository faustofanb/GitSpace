//! 纯内存 DAG 校验、成环检测、子图裁剪、断点续跑集合计算与分层自动布局。

use super::model::{
    ArtifactExportSpec, CanvasPos, DependencyTrigger, JobDependency, JobSpec, JobStatus,
    PipelineSpec, RunRecordV2, StageSpec, StepKind, StepSpec, default_matrix_stages,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// DAG 校验错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DagError {
    /// 可读中文错误说明。
    pub message: String,
}

impl std::fmt::Display for DagError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// DAG 校验与拓扑分层分析结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DagAnalysis {
    /// 拓扑排序后的节点 ID 序列。
    pub ordered_ids: Vec<String>,
    /// 按最长依赖路径分层的波次（每波为一组可并发执行的节点 ID）。
    pub waves: Vec<Vec<String>>,
    /// 每个节点所在深度层级（0 为根节点层）。
    pub depths: BTreeMap<String, usize>,
    /// 反向邻接表：上游 ID -> 下游 ID 列表。
    pub dependents: BTreeMap<String, Vec<String>>,
}

/// 三色 DFS 寻找有向图环路，返回首尾闭合的节点下标序列。
fn find_cycle(adj: &[Vec<usize>]) -> Option<Vec<usize>> {
    fn dfs(
        u: usize,
        adj: &[Vec<usize>],
        color: &mut [u8],
        stack: &mut Vec<usize>,
    ) -> Option<Vec<usize>> {
        color[u] = 1;
        stack.push(u);
        for &v in &adj[u] {
            if color[v] == 1 {
                if let Some(pos) = stack.iter().position(|&x| x == v) {
                    let mut cycle = stack[pos..].to_vec();
                    cycle.push(v);
                    return Some(cycle);
                }
                return Some(vec![u, v, u]);
            }
            if color[v] == 0
                && let Some(cycle) = dfs(v, adj, color, stack)
            {
                return Some(cycle);
            }
        }
        stack.pop();
        color[u] = 2;
        None
    }

    let mut color = vec![0u8; adj.len()];
    let mut stack = Vec::new();
    for i in 0..adj.len() {
        if color[i] == 0
            && let Some(cycle) = dfs(i, adj, &mut color, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

/// 校验节点集合的 DAG 合法性（重复 ID、悬空引用、自环与有向环路）。
pub fn validate_dag(jobs: &[JobSpec]) -> Result<DagAnalysis, DagError> {
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, job) in jobs.iter().enumerate() {
        let id = job.id.trim();
        if id.is_empty() {
            return Err(DagError {
                message: format!("存在空 ID 的节点：「{}」", job.name),
            });
        }
        if id_to_idx.insert(id, idx).is_some() {
            return Err(DagError {
                message: format!("检测到重复的节点 ID：{id}"),
            });
        }
    }

    let n = jobs.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree = vec![0usize; n];
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (idx, job) in jobs.iter().enumerate() {
        let mut seen = BTreeSet::new();
        for dep in &job.needs {
            let dep_id = dep.job_id.trim();
            if dep_id == job.id.trim() {
                return Err(DagError {
                    message: format!("节点「{}」不能依赖自身", job.name),
                });
            }
            let Some(&dep_idx) = id_to_idx.get(dep_id) else {
                return Err(DagError {
                    message: format!("节点「{}」引用了不存在的前置依赖「{dep_id}」", job.name),
                });
            };
            if seen.insert(dep_idx) {
                adj[dep_idx].push(idx);
                indegree[idx] += 1;
                dependents
                    .entry(dep_id.to_owned())
                    .or_default()
                    .push(job.id.clone());
            }
        }
    }

    if let Some(cycle) = find_cycle(&adj) {
        let path = cycle
            .iter()
            .map(|&i| jobs[i].name.as_str())
            .collect::<Vec<_>>()
            .join(" → ");
        return Err(DagError {
            message: format!("检测到循环依赖：{path}"),
        });
    }

    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter(|(_, deg)| **deg == 0)
        .map(|(i, _)| i)
        .collect();
    let mut depth_vec = vec![0usize; n];
    let mut ordered_indices = Vec::with_capacity(n);
    while let Some(u) = queue.pop_front() {
        ordered_indices.push(u);
        for &v in &adj[u] {
            if depth_vec[u] + 1 > depth_vec[v] {
                depth_vec[v] = depth_vec[u] + 1;
            }
            indegree[v] = indegree[v].saturating_sub(1);
            if indegree[v] == 0 {
                queue.push_back(v);
            }
        }
    }

    let ordered_ids: Vec<String> = ordered_indices
        .iter()
        .map(|&i| jobs[i].id.clone())
        .collect();
    let mut depths: BTreeMap<String, usize> = BTreeMap::new();
    let mut buckets: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for &i in &ordered_indices {
        depths.insert(jobs[i].id.clone(), depth_vec[i]);
        buckets
            .entry(depth_vec[i])
            .or_default()
            .push(jobs[i].id.clone());
    }
    let waves: Vec<Vec<String>> = buckets.into_values().collect();

    Ok(DagAnalysis {
        ordered_ids,
        waves,
        depths,
        dependents,
    })
}

/// 毫秒级判断新增依赖边 `from_job_id -> to_job_id`（即 `to` 依赖 `from`）是否会构成环路。
pub fn would_create_cycle(jobs: &[JobSpec], from_job_id: &str, to_job_id: &str) -> bool {
    let from_id = from_job_id.trim();
    let to_id = to_job_id.trim();
    if from_id == to_id {
        return true;
    }
    // 构建下游邻接表：upstream -> [downstream]
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for job in jobs {
        for dep in &job.needs {
            adj.entry(dep.job_id.trim())
                .or_default()
                .push(job.id.trim());
        }
    }
    // 若从 to_id 沿着现有下游边已能到达 from_id，则再添加 from -> to 必成环。
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(to_id);
    queue.push_back(to_id);
    while let Some(cur) = queue.pop_front() {
        if let Some(nexts) = adj.get(cur) {
            for &nxt in nexts {
                if nxt == from_id {
                    return true;
                }
                if visited.insert(nxt) {
                    queue.push_back(nxt);
                }
            }
        }
    }
    false
}

/// 按选中节点集合裁剪待执行子图，保留内部边，同时返回被忽略的集合外依赖 `(节点名, 外部依赖 ID)`。
pub fn prune_subgraph(
    jobs: &[JobSpec],
    selected_ids: &BTreeSet<String>,
) -> (Vec<JobSpec>, Vec<(String, String)>) {
    let mut pruned = Vec::new();
    let mut ignored = Vec::new();
    for job in jobs {
        if !selected_ids.contains(&job.id) {
            continue;
        }
        let mut copy = job.clone();
        let mut kept_needs = Vec::new();
        for dep in &job.needs {
            if selected_ids.contains(&dep.job_id) {
                kept_needs.push(dep.clone());
            } else {
                ignored.push((job.name.clone(), dep.job_id.clone()));
            }
        }
        copy.needs = kept_needs;
        pruned.push(copy);
    }
    (pruned, ignored)
}

/// 基于上次运行记录计算断点续跑节点集合（仅覆盖上次记录范围内的未通过节点及其同范围传递下游）。
pub fn compute_resume_set(jobs: &[JobSpec], prior: &RunRecordV2) -> BTreeSet<String> {
    let mut status_map: BTreeMap<&str, JobStatus> = BTreeMap::new();
    for rec in &prior.jobs {
        status_map.insert(rec.id.as_str(), rec.status);
    }
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for job in jobs {
        for dep in &job.needs {
            dependents
                .entry(dep.job_id.as_str())
                .or_default()
                .push(job.id.as_str());
        }
    }
    let mut resume = BTreeSet::new();
    let mut queue = VecDeque::new();
    for job in jobs {
        if !job.enabled {
            continue;
        }
        // 上次局部运行未包含的节点不拉入续跑集合。
        let needs_rerun = matches!(
            status_map.get(job.id.as_str()).copied(),
            Some(status) if status != JobStatus::Passed
        );
        if needs_rerun && resume.insert(job.id.clone()) {
            queue.push_back(job.id.as_str());
        }
    }
    while let Some(cur) = queue.pop_front() {
        if let Some(nexts) = dependents.get(cur) {
            for &nxt in nexts {
                if status_map.get(nxt).is_some_and(|s| *s != JobStatus::Passed)
                    && jobs.iter().any(|j| j.id == nxt && j.enabled)
                    && resume.insert(nxt.to_owned())
                {
                    queue.push_back(nxt);
                }
            }
        }
    }
    resume
}

/// 按最长依赖路径分列执行自动布局，写入每个节点的画布坐标 `ui_pos`。
pub fn auto_layout_pipeline(jobs: &mut [JobSpec]) {
    if jobs.is_empty() {
        return;
    }
    let Ok(analysis) = validate_dag(jobs) else {
        // 成环时回退为等距网格排列，避免节点重叠无法操作。
        for (idx, job) in jobs.iter_mut().enumerate() {
            let col = (idx % 3) as f32;
            let row = (idx / 3) as f32;
            job.ui_pos = Some(CanvasPos {
                x: 48.0 + col * 290.0,
                y: 44.0 + row * 124.0,
            });
        }
        return;
    };

    let mut pos_by_id: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, job) in jobs.iter().enumerate() {
        pos_by_id.insert(job.id.clone(), idx);
    }

    // 同一层按上游平均行序（重心）排序，减少连线交叉。
    let mut row_order: BTreeMap<String, f32> = BTreeMap::new();
    let col_gap = 316.0_f32;
    let row_gap = 128.0_f32;
    let start_x = 48.0_f32;
    let start_y = 64.0_f32;

    for (wave_idx, wave) in analysis.waves.iter().enumerate() {
        let mut sorted = wave.clone();
        sorted.sort_by(|a, b| {
            let ja = &jobs[pos_by_id[a]];
            let jb = &jobs[pos_by_id[b]];
            let bary = |j: &JobSpec| -> f32 {
                let vals: Vec<f32> = j
                    .needs
                    .iter()
                    .filter_map(|d| row_order.get(&d.job_id).copied())
                    .collect();
                if vals.is_empty() {
                    pos_by_id.get(&j.id).copied().unwrap_or(0) as f32
                } else {
                    vals.iter().sum::<f32>() / vals.len() as f32
                }
            };
            bary(ja)
                .partial_cmp(&bary(jb))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| ja.lane_id.cmp(&jb.lane_id))
                .then_with(|| ja.name.cmp(&jb.name))
        });
        for (row_idx, id) in sorted.iter().enumerate() {
            row_order.insert(id.clone(), row_idx as f32);
            if let Some(&idx) = pos_by_id.get(id) {
                jobs[idx].ui_pos = Some(CanvasPos {
                    x: start_x + wave_idx as f32 * col_gap,
                    y: start_y + row_idx as f32 * row_gap,
                });
            }
        }
    }
}

/// 格式化拓扑波次摘要（用于检查器与确认弹窗）。
pub fn format_dag_waves_summary(jobs: &[JobSpec], analysis: &DagAnalysis) -> String {
    let name_map: BTreeMap<&str, &str> = jobs
        .iter()
        .map(|j| (j.id.as_str(), j.name.as_str()))
        .collect();
    analysis
        .waves
        .iter()
        .enumerate()
        .map(|(i, wave)| {
            let names: Vec<&str> = wave
                .iter()
                .map(|id| name_map.get(id.as_str()).copied().unwrap_or(id.as_str()))
                .collect();
            format!("波次 {}: {}", i + 1, names.join("、"))
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

/// 复合 DAG 节点拆分模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobSplitMode {
    /// 2 段式拆分：构建与上传（或 WGT 打包校验）→ 远端部署（或 WGT 接口发布）。
    BuildUploadAndDeploy,
    /// 3 段式拆分：构建校验 → 独立 SSH 上传 → 远端部署（也支持将已拆 2 段的构建上传节点再拆为构建 → 上传）。
    BuildUploadDeployThreeStage,
}

/// 复用含阶段栅栏的实际依赖图，检查前向引用和无依赖的跨节点读取。
/// 不求值凭据，也不把变量内容重新当表达式执行。
pub fn validate_step_references(p: &PipelineSpec) -> Result<(), String> {
    let jobs = compile_effective_jobs(&p.stages, &p.jobs);
    let by_id: BTreeMap<_, _> = jobs.iter().map(|j| (j.id.as_str(), j)).collect();
    for job in &jobs {
        let mut upstream = BTreeSet::new();
        let mut queue = vec![job];
        while let Some(node) = queue.pop() {
            for edge in &node.needs {
                if let Some(prev) = by_id.get(edge.job_id.as_str())
                    && upstream.insert(prev.id.as_str())
                {
                    queue.push(*prev);
                }
            }
        }
        let mut before = BTreeSet::new();
        for step in &job.steps {
            let at = format!("{}.{}", job.id, step.id);
            if job.enabled && step.enabled {
                let raw = serde_json::to_string(step).map_err(|_| format!("{at} 步骤编码失败"))?;
                let mut rest = raw.as_str();
                while let Some((_, body)) = rest.split_once("${{") {
                    let Some((key, tail)) = body.split_once("}}") else {
                        return Err(format!("{at} 表达式未闭合"));
                    };
                    rest = tail;
                    let name = key.trim();
                    if name.is_empty() {
                        return Err(format!("{at} 表达式为空"));
                    }
                    let mut parts = name.split('.');
                    let (Some(namespace), Some(id)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    if namespace == "jobs" && !upstream.contains(id) {
                        return Err(format!("{at} 引用的节点 {id} 未列入上游依赖"));
                    }
                    if namespace == "steps" && !before.contains(id) {
                        return Err(format!("{at} 引用的步骤 {id} 不存在或尚未执行"));
                    }
                    if namespace == "inputs" && !p.inputs.iter().any(|i| i.key == id) {
                        return Err(format!("{at} 引用的流水线输入 {id} 未声明"));
                    }
                }
            }
            before.insert(step.id.as_str());
        }
    }
    Ok(())
}

/// 判断节点步骤参数中是否通过 `${{ jobs.<upstream_id>.* }}` 引用了指定上游节点。
pub fn job_references_upstream_job(job: &JobSpec, upstream_id: &str) -> bool {
    let uid = upstream_id.trim();
    if uid.is_empty() {
        return false;
    }
    let Ok(serialized) = serde_json::to_string(&job.steps) else {
        return false;
    };
    let needle = format!("jobs.{uid}.");
    let mut start = 0usize;
    while let Some(rel) = serialized[start..].find(&needle) {
        let abs = start + rel;
        let prev_ok = abs == 0
            || !serialized[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
        if prev_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

/// 判断是否为旧版自动生成的主机/API 默认互斥组（用户自定义组返回 `false`）。
pub fn is_auto_default_resource_group(grp: &str) -> bool {
    let trimmed = grp.trim();
    trimmed.starts_with("ssh:") || trimmed.starts_with("api:")
}

/// 查找 SSH 复合节点的部署边界下标（首个 `SshExec`，或出现在校验/上传之后的 `LocalScript`）。
fn find_ssh_deploy_boundary(steps: &[StepSpec]) -> Option<usize> {
    let mut seen_build_or_upload = false;
    for (idx, step) in steps.iter().enumerate() {
        match &step.kind {
            StepKind::SshExec(_) => return Some(idx),
            StepKind::LocalScript(_) if seen_build_or_upload => return Some(idx),
            StepKind::Command(_)
            | StepKind::ArchivePack(_)
            | StepKind::ArtifactVerify(_)
            | StepKind::SshUpload(_) => {
                seen_build_or_upload = true;
            }
            _ => {}
        }
    }
    None
}

/// 查找 WGT / HTTP OTA 复合节点的发布边界下标（前面已有构建/打包/校验步骤的首个 `HttpRequest`）。
fn find_http_publish_boundary(steps: &[StepSpec]) -> Option<usize> {
    let mut seen_build_or_pack = false;
    for (idx, step) in steps.iter().enumerate() {
        match &step.kind {
            StepKind::HttpRequest(_) if seen_build_or_pack => return Some(idx),
            StepKind::Command(_) | StepKind::ArchivePack(_) | StepKind::ArtifactVerify(_) => {
                seen_build_or_pack = true;
            }
            _ => {}
        }
    }
    None
}

/// 查找首个位于构建/打包/校验之后的 `SshUpload` 步骤下标。
fn find_upload_boundary(steps: &[StepSpec]) -> Option<usize> {
    let mut seen_build = false;
    for (idx, step) in steps.iter().enumerate() {
        match &step.kind {
            StepKind::SshUpload(_) if seen_build => return Some(idx),
            StepKind::Command(_) | StepKind::ArchivePack(_) | StepKind::ArtifactVerify(_) => {
                seen_build = true;
            }
            _ => {}
        }
    }
    None
}

/// 判断给定节点是否支持按指定模式拆分为细粒度 DAG 节点。
pub fn can_split_job(job: &JobSpec, mode: JobSplitMode) -> bool {
    match mode {
        JobSplitMode::BuildUploadAndDeploy => {
            if let Some(deploy_idx) = find_ssh_deploy_boundary(&job.steps)
                && deploy_idx > 0
                && job.steps[..deploy_idx].iter().any(|s| {
                    matches!(
                        s.kind,
                        StepKind::Command(_)
                            | StepKind::ArchivePack(_)
                            | StepKind::ArtifactVerify(_)
                            | StepKind::SshUpload(_)
                    )
                })
            {
                return true;
            }
            find_http_publish_boundary(&job.steps).is_some_and(|idx| idx > 0)
        }
        JobSplitMode::BuildUploadDeployThreeStage => {
            let Some(upload_idx) = find_upload_boundary(&job.steps) else {
                return false;
            };
            let has_ssh_exec = job.steps[upload_idx + 1..]
                .iter()
                .any(|s| matches!(s.kind, StepKind::SshExec(_)));
            if has_ssh_exec {
                return true;
            }
            // 允许将已拆为 2 段的「构建上传」节点继续拆分为「构建 → 上传」。
            !job.steps
                .iter()
                .any(|s| matches!(s.kind, StepKind::SshExec(_) | StepKind::HttpRequest(_)))
        }
    }
}

/// 在保留集合内分配不冲突的节点 ID。
fn unique_job_id(reserved: &mut BTreeSet<String>, base: &str) -> String {
    let clean = base.trim().trim_matches('-');
    let stem = if clean.is_empty() { "job" } else { clean };
    if reserved.insert(stem.to_owned()) {
        return stem.to_owned();
    }
    for i in 2..999 {
        let cand = format!("{stem}-{i}");
        if reserved.insert(cand.clone()) {
            return cand;
        }
    }
    let fallback = format!("{stem}-split");
    reserved.insert(fallback.clone());
    fallback
}

/// 按边界安全替换表达式标识符片段（避免误改写更长前缀或带点路径）。
pub(super) fn replace_expr_token(
    text: &str,
    needle: &str,
    replacement: &str,
    check_after: bool,
) -> String {
    if !text.contains(needle) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(needle) {
        let prev_char = rest[..pos]
            .chars()
            .next_back()
            .or_else(|| out.chars().next_back());
        let after_slice = &rest[pos + needle.len()..];
        let next_char = after_slice.chars().next();
        let prev_ok =
            prev_char.is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.')));
        let after_ok =
            !check_after || next_char.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        out.push_str(&rest[..pos]);
        if prev_ok && after_ok {
            out.push_str(replacement);
        } else {
            out.push_str(needle);
        }
        rest = after_slice;
    }
    out.push_str(rest);
    out
}

/// 递归重写 `serde_json::Value` 中的全部字符串字段。
pub(super) fn map_json_strings(val: &mut serde_json::Value, f: &dyn Fn(&str) -> String) {
    match val {
        serde_json::Value::String(s) => *s = f(s),
        serde_json::Value::Array(arr) => {
            for item in arr {
                map_json_strings(item, f);
            }
        }
        serde_json::Value::Object(map) => {
            for v in map.values_mut() {
                map_json_strings(v, f);
            }
        }
        _ => {}
    }
}

/// 将步骤列表内对上游步骤输出/产物及版本号的引用改写为跨节点 `jobs.<job_id>.*` 表达式。
fn rewrite_steps_refs(
    steps: &mut [StepSpec],
    step_to_job: &[(String, String)],
    version_job_id: Option<&str>,
) {
    let Ok(mut val) = serde_json::to_value(&*steps) else {
        return;
    };
    map_json_strings(&mut val, &|raw| {
        let mut s = raw.to_owned();
        for (sid, jid) in step_to_job {
            s = replace_expr_token(
                &s,
                &format!("steps.{sid}.outputs."),
                &format!("jobs.{jid}.outputs."),
                false,
            );
            s = replace_expr_token(
                &s,
                &format!("steps.{sid}.artifacts."),
                &format!("jobs.{jid}.artifacts."),
                false,
            );
        }
        if let Some(vid) = version_job_id {
            s = replace_expr_token(
                &s,
                "version.name",
                &format!("jobs.{vid}.outputs.version_name"),
                true,
            );
            s = replace_expr_token(
                &s,
                "version.code",
                &format!("jobs.{vid}.outputs.version_code"),
                true,
            );
        }
        s
    });
    if let Ok(rewritten) = serde_json::from_value::<Vec<StepSpec>>(val) {
        for (dst, src) in steps.iter_mut().zip(rewritten) {
            *dst = src;
        }
    }
}

/// 从构建/校验步骤列表中推导主导出产物名。
fn primary_artifact_name(steps: &[StepSpec], exports: &[ArtifactExportSpec]) -> String {
    for st in steps.iter().rev() {
        match &st.kind {
            StepKind::ArtifactVerify(vf) => {
                if let Some(name) = vf
                    .artifact_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return name.to_owned();
                }
                return "primary".into();
            }
            StepKind::ArchivePack(pk) => {
                let name = pk.artifact_name.trim();
                if !name.is_empty() {
                    return name.to_owned();
                }
            }
            _ => {}
        }
    }
    exports
        .first()
        .map(|a| a.name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("primary")
        .to_owned()
}

/// 将单条复合节点就地拆分为 2 段或 3 段细粒度 DAG 节点，返回新生成的节点 ID 列表。
pub fn split_job_in_pipeline(
    jobs: &mut Vec<JobSpec>,
    job_id: &str,
    mode: JobSplitMode,
) -> Result<Vec<String>, DagError> {
    let Some(pos) = jobs.iter().position(|j| j.id == job_id) else {
        return Err(DagError {
            message: format!("未找到要拆分的节点：{job_id}"),
        });
    };
    if !can_split_job(&jobs[pos], mode) {
        return Err(DagError {
            message: format!("节点「{}」当前步骤结构不支持该模式拆分", jobs[pos].name),
        });
    }

    let orig = jobs.remove(pos);
    let mut reserved: BTreeSet<String> = jobs.iter().map(|j| j.id.clone()).collect();
    let group_key = orig
        .group_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| orig.id.clone());
    let base_pos = orig.ui_pos;

    match mode {
        JobSplitMode::BuildUploadAndDeploy => {
            let ssh_boundary = find_ssh_deploy_boundary(&orig.steps);
            let is_wgt = ssh_boundary.is_none();
            let split_idx = ssh_boundary
                .or_else(|| find_http_publish_boundary(&orig.steps))
                .ok_or_else(|| DagError {
                    message: format!("节点「{}」缺少可拆分边界", orig.name),
                })?;

            let head_steps = orig.steps[..split_idx].to_vec();
            let mut tail_steps = orig.steps[split_idx..].to_vec();
            let stem = orig.id.strip_suffix("-build").unwrap_or(&orig.id);
            let base_name = orig
                .name
                .strip_suffix(" · 构建上传")
                .or_else(|| orig.name.strip_suffix(" · 打包"))
                .unwrap_or(&orig.name);

            let (head_id, tail_id, head_name, tail_name, head_lane, tail_lane) = if is_wgt {
                (
                    unique_job_id(&mut reserved, &format!("{stem}-build")),
                    unique_job_id(&mut reserved, &format!("{stem}-publish")),
                    format!("{base_name} · 打包"),
                    format!("{base_name} · 发布"),
                    Some("wgt-build".to_owned()),
                    Some("wgt-publish".to_owned()),
                )
            } else {
                let tail_lane = match orig.lane_id.as_deref() {
                    Some("backend") => Some("deploy-backend".to_owned()),
                    Some("infra") => Some("deploy-infra".to_owned()),
                    _ => Some("deploy-frontend".to_owned()),
                };
                (
                    unique_job_id(&mut reserved, &format!("{stem}-build")),
                    unique_job_id(&mut reserved, &format!("{stem}-deploy")),
                    format!("{base_name} · 构建上传"),
                    format!("{base_name} · 远端部署"),
                    Some("build".to_owned()),
                    tail_lane,
                )
            };

            let step_map: Vec<(String, String)> = head_steps
                .iter()
                .map(|s| (s.id.clone(), head_id.clone()))
                .collect();
            rewrite_steps_refs(&mut tail_steps, &step_map, Some(&head_id));

            let primary_art = primary_artifact_name(&head_steps, &orig.artifacts);
            for st in &mut tail_steps {
                if let StepKind::SshExec(ref mut sx) = st.kind
                    && sx.fallback_local_path.is_none()
                {
                    sx.fallback_local_path = Some(format!(
                        "${{{{ jobs.{head_id}.artifacts.{primary_art}.path }}}}"
                    ));
                }
            }

            let mut tail_needs = orig.needs.clone();
            if !tail_needs.iter().any(|d| d.job_id == head_id) {
                tail_needs.push(JobDependency {
                    job_id: head_id.clone(),
                    trigger: DependencyTrigger::OnSuccess,
                });
            }

            let head_job = JobSpec {
                id: head_id.clone(),
                name: head_name,
                enabled: orig.enabled,
                stage_id: Some("build".to_owned()),
                lane_id: head_lane,
                group_key: Some(group_key.clone()),
                ui_pos: base_pos,
                needs: Vec::new(),
                repo_binding: orig.repo_binding.clone(),
                resource_group: None,
                condition: orig.condition.clone(),
                timeout_secs: orig.timeout_secs,
                retry: orig.retry.clone(),
                continue_on_error: orig.continue_on_error,
                steps: head_steps,
                artifacts: orig.artifacts.clone(),
            };
            let tail_stage = if !is_wgt
                && matches!(
                    orig.lane_id.as_deref(),
                    Some("backend" | "deploy-backend" | "infra" | "deploy-infra")
                ) {
                Some("deploy-backend".to_owned())
            } else {
                Some("deploy-other".to_owned())
            };
            let tail_job = JobSpec {
                id: tail_id.clone(),
                name: tail_name,
                enabled: orig.enabled,
                stage_id: tail_stage,
                lane_id: tail_lane,
                group_key: Some(group_key),
                ui_pos: base_pos.map(|p| CanvasPos {
                    x: p.x + 290.0,
                    y: p.y,
                }),
                needs: tail_needs,
                repo_binding: None,
                resource_group: orig
                    .resource_group
                    .filter(|g| !is_auto_default_resource_group(g)),
                condition: orig.condition,
                timeout_secs: orig.timeout_secs,
                retry: orig.retry,
                continue_on_error: orig.continue_on_error,
                steps: tail_steps,
                artifacts: Vec::new(),
            };

            // 重定向其余节点原对 `orig.id` 的依赖边到 `tail_id`。
            for j in jobs.iter_mut() {
                for dep in &mut j.needs {
                    if dep.job_id == orig.id {
                        dep.job_id = tail_id.clone();
                    }
                }
            }
            jobs.insert(pos, head_job);
            jobs.insert(pos + 1, tail_job);
            Ok(vec![head_id, tail_id])
        }
        JobSplitMode::BuildUploadDeployThreeStage => {
            let upload_idx = find_upload_boundary(&orig.steps).ok_or_else(|| DagError {
                message: format!("节点「{}」缺少 SSH 上传边界", orig.name),
            })?;
            let deploy_idx = find_ssh_deploy_boundary(&orig.steps[upload_idx + 1..])
                .map(|rel| upload_idx + 1 + rel);

            if let Some(d_idx) = deploy_idx {
                // 3 合 1 节点拆分为 build -> upload -> deploy
                let build_steps = orig.steps[..upload_idx].to_vec();
                let mut upload_steps = orig.steps[upload_idx..d_idx].to_vec();
                let mut deploy_steps = orig.steps[d_idx..].to_vec();
                let stem = orig.id.strip_suffix("-build").unwrap_or(&orig.id);
                let base_name = orig.name.strip_suffix(" · 构建上传").unwrap_or(&orig.name);

                let build_id = unique_job_id(&mut reserved, &format!("{stem}-build"));
                let upload_id = unique_job_id(&mut reserved, &format!("{stem}-upload"));
                let deploy_id = unique_job_id(&mut reserved, &format!("{stem}-deploy"));

                let build_map: Vec<(String, String)> = build_steps
                    .iter()
                    .map(|s| (s.id.clone(), build_id.clone()))
                    .collect();
                rewrite_steps_refs(&mut upload_steps, &build_map, Some(&build_id));

                let mut dep_map = build_map;
                for st in &upload_steps {
                    dep_map.push((st.id.clone(), upload_id.clone()));
                }
                rewrite_steps_refs(&mut deploy_steps, &dep_map, Some(&build_id));

                let primary_art = primary_artifact_name(&build_steps, &orig.artifacts);
                for st in &mut deploy_steps {
                    if let StepKind::SshExec(ref mut sx) = st.kind
                        && sx.fallback_local_path.is_none()
                    {
                        sx.fallback_local_path = Some(format!(
                            "${{{{ jobs.{build_id}.artifacts.{primary_art}.path }}}}"
                        ));
                    }
                }

                let mut deploy_needs = orig.needs.clone();
                if !deploy_needs.iter().any(|d| d.job_id == upload_id) {
                    deploy_needs.push(JobDependency {
                        job_id: upload_id.clone(),
                        trigger: DependencyTrigger::OnSuccess,
                    });
                }
                let deploy_lane = match orig.lane_id.as_deref() {
                    Some("backend") => Some("deploy-backend".to_owned()),
                    Some("infra") => Some("deploy-infra".to_owned()),
                    _ => Some("deploy-frontend".to_owned()),
                };

                let deploy_stage = if matches!(
                    orig.lane_id.as_deref(),
                    Some("backend" | "deploy-backend" | "infra" | "deploy-infra")
                ) {
                    Some("deploy-backend".to_owned())
                } else {
                    Some("deploy-other".to_owned())
                };
                let build_job = JobSpec {
                    id: build_id.clone(),
                    name: format!("{base_name} · 构建"),
                    enabled: orig.enabled,
                    stage_id: Some("build".to_owned()),
                    lane_id: Some("build".to_owned()),
                    group_key: Some(group_key.clone()),
                    ui_pos: base_pos,
                    needs: Vec::new(),
                    repo_binding: orig.repo_binding,
                    resource_group: None,
                    condition: orig.condition.clone(),
                    timeout_secs: orig.timeout_secs,
                    retry: orig.retry.clone(),
                    continue_on_error: orig.continue_on_error,
                    steps: build_steps,
                    artifacts: orig.artifacts,
                };
                let upload_job = JobSpec {
                    id: upload_id.clone(),
                    name: format!("{base_name} · 上传"),
                    enabled: orig.enabled,
                    stage_id: Some("upload".to_owned()),
                    lane_id: Some("upload".to_owned()),
                    group_key: Some(group_key.clone()),
                    ui_pos: base_pos.map(|p| CanvasPos {
                        x: p.x + 290.0,
                        y: p.y,
                    }),
                    needs: vec![JobDependency {
                        job_id: build_id.clone(),
                        trigger: DependencyTrigger::OnSuccess,
                    }],
                    repo_binding: None,
                    resource_group: None,
                    condition: orig.condition.clone(),
                    timeout_secs: orig.timeout_secs,
                    retry: orig.retry.clone(),
                    continue_on_error: orig.continue_on_error,
                    steps: upload_steps,
                    artifacts: Vec::new(),
                };
                let deploy_job = JobSpec {
                    id: deploy_id.clone(),
                    name: format!("{base_name} · 远端部署"),
                    enabled: orig.enabled,
                    stage_id: deploy_stage,
                    lane_id: deploy_lane,
                    group_key: Some(group_key),
                    ui_pos: base_pos.map(|p| CanvasPos {
                        x: p.x + 580.0,
                        y: p.y,
                    }),
                    needs: deploy_needs,
                    repo_binding: None,
                    resource_group: orig
                        .resource_group
                        .filter(|g| !is_auto_default_resource_group(g)),
                    condition: orig.condition,
                    timeout_secs: orig.timeout_secs,
                    retry: orig.retry,
                    continue_on_error: orig.continue_on_error,
                    steps: deploy_steps,
                    artifacts: Vec::new(),
                };

                for j in jobs.iter_mut() {
                    for dep in &mut j.needs {
                        if dep.job_id == orig.id {
                            dep.job_id = deploy_id.clone();
                        }
                    }
                }
                jobs.insert(pos, build_job);
                jobs.insert(pos + 1, upload_job);
                jobs.insert(pos + 2, deploy_job);
                Ok(vec![build_id, upload_id, deploy_id])
            } else {
                // 已有 2 段「构建上传」节点继续拆分为 build -> upload
                let build_steps = orig.steps[..upload_idx].to_vec();
                let mut upload_steps = orig.steps[upload_idx..].to_vec();
                let stem = orig.id.strip_suffix("-build").unwrap_or(&orig.id);
                let base_name = orig.name.strip_suffix(" · 构建上传").unwrap_or(&orig.name);

                let build_id = unique_job_id(&mut reserved, &orig.id);
                let upload_id = unique_job_id(&mut reserved, &format!("{stem}-upload"));
                let build_map: Vec<(String, String)> = build_steps
                    .iter()
                    .map(|s| (s.id.clone(), build_id.clone()))
                    .collect();
                rewrite_steps_refs(&mut upload_steps, &build_map, Some(&build_id));

                let build_job = JobSpec {
                    id: build_id.clone(),
                    name: format!("{base_name} · 构建"),
                    enabled: orig.enabled,
                    stage_id: Some("build".to_owned()),
                    lane_id: Some("build".to_owned()),
                    group_key: Some(group_key.clone()),
                    ui_pos: base_pos,
                    needs: orig.needs,
                    repo_binding: orig.repo_binding,
                    resource_group: None,
                    condition: orig.condition.clone(),
                    timeout_secs: orig.timeout_secs,
                    retry: orig.retry.clone(),
                    continue_on_error: orig.continue_on_error,
                    steps: build_steps,
                    artifacts: orig.artifacts,
                };
                let upload_job = JobSpec {
                    id: upload_id.clone(),
                    name: format!("{base_name} · 上传"),
                    enabled: orig.enabled,
                    stage_id: Some("upload".to_owned()),
                    lane_id: Some("upload".to_owned()),
                    group_key: Some(group_key),
                    ui_pos: base_pos.map(|p| CanvasPos {
                        x: p.x + 290.0,
                        y: p.y,
                    }),
                    needs: vec![JobDependency {
                        job_id: build_id.clone(),
                        trigger: DependencyTrigger::OnSuccess,
                    }],
                    repo_binding: None,
                    resource_group: orig
                        .resource_group
                        .filter(|g| !is_auto_default_resource_group(g)),
                    condition: orig.condition,
                    timeout_secs: orig.timeout_secs,
                    retry: orig.retry,
                    continue_on_error: orig.continue_on_error,
                    steps: upload_steps,
                    artifacts: Vec::new(),
                };

                // 将全流水线对旧节点 remote_staged 的引用重写至新 upload 节点，并更新对应部署节点依赖。
                let staged_old = format!("jobs.{}.outputs.remote_staged", orig.id);
                let staged_new = format!("jobs.{upload_id}.outputs.remote_staged");
                for j in jobs.iter_mut() {
                    let old_dep_idx = j.needs.iter().position(|d| d.job_id == orig.id);
                    let mut refs_staged = false;
                    if let Ok(mut val) = serde_json::to_value(&j.steps) {
                        let before = serde_json::to_string(&val).unwrap_or_default();
                        if before.contains(&staged_old) {
                            refs_staged = true;
                            map_json_strings(&mut val, &|s| {
                                replace_expr_token(s, &staged_old, &staged_new, true)
                            });
                            if let Ok(new_steps) = serde_json::from_value::<Vec<StepSpec>>(val) {
                                j.steps = new_steps;
                            }
                        }
                    }
                    let has_ssh_exec = j
                        .steps
                        .iter()
                        .any(|s| matches!(s.kind, StepKind::SshExec(_)));
                    if let Some(di) = old_dep_idx {
                        if refs_staged || has_ssh_exec {
                            j.needs[di].job_id = upload_id.clone();
                            // 如果旧节点产物仍被引用（如 fallback_local_path），保留对 build_id 的显式边便于联动。
                            if build_id != orig.id
                                && let Ok(mut val) = serde_json::to_value(&j.steps)
                            {
                                let old_art = format!("jobs.{}.artifacts.", orig.id);
                                let new_art = format!("jobs.{build_id}.artifacts.");
                                map_json_strings(&mut val, &|s| {
                                    replace_expr_token(s, &old_art, &new_art, false)
                                });
                                if let Ok(new_steps) = serde_json::from_value::<Vec<StepSpec>>(val)
                                {
                                    j.steps = new_steps;
                                }
                            }
                            if job_references_upstream_job(j, &build_id)
                                && !j.needs.iter().any(|d| d.job_id == build_id)
                            {
                                j.needs.push(JobDependency {
                                    job_id: build_id.clone(),
                                    trigger: DependencyTrigger::OnSuccess,
                                });
                            }
                        } else if build_id != orig.id {
                            j.needs[di].job_id = build_id.clone();
                        }
                    }
                }

                jobs.insert(pos, build_job);
                jobs.insert(pos + 1, upload_job);
                Ok(vec![build_id, upload_id])
            }
        }
    }
}

/// 批量拆分流水线中所有符合指定模式的复合节点，并自动按波次重新布局。
pub fn split_pipeline_coarse_jobs(jobs: &mut Vec<JobSpec>, mode: JobSplitMode) -> usize {
    let targets: Vec<String> = jobs
        .iter()
        .filter(|j| can_split_job(j, mode))
        .map(|j| j.id.clone())
        .collect();
    let mut split_count = 0usize;
    for id in targets {
        if split_job_in_pipeline(jobs, &id, mode).is_ok() {
            split_count += 1;
        }
    }
    if split_count > 0 {
        auto_layout_pipeline(jobs);
    }
    split_count
}

/// 一键清除所有节点上旧版自动生成的 `ssh:*` / `api:*` 主机级串行互斥锁（保留用户自定义组）。
pub fn clear_default_resource_groups(jobs: &mut [JobSpec]) -> usize {
    let mut cleared = 0usize;
    for j in jobs {
        if let Some(ref grp) = j.resource_group
            && is_auto_default_resource_group(grp)
        {
            j.resource_group = None;
            cleared += 1;
        }
    }
    cleared
}

/// 切换节点启用状态；开启 `smart_link` 时自动联动同组件或产物/输出引用链上下游，不跨服务误勾。
/// 返回除 `job_id` 外被额外联动修改状态的节点 ID 列表。
pub fn set_job_enabled_smart(
    jobs: &mut [JobSpec],
    job_id: &str,
    enabled: bool,
    smart_link: bool,
) -> Vec<String> {
    let Some(start_idx) = jobs.iter().position(|j| j.id == job_id) else {
        return Vec::new();
    };
    jobs[start_idx].enabled = enabled;
    if !smart_link {
        return Vec::new();
    }

    let mut changed = Vec::new();
    if enabled {
        // 向上 BFS：启用同 group_key 或被当前节点引用产物/输出的上游生产节点。
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(job_id.to_owned());
        queue.push_back(job_id.to_owned());
        while let Some(cur_id) = queue.pop_front() {
            let Some(cur_job) = jobs.iter().find(|j| j.id == cur_id).cloned() else {
                continue;
            };
            for dep in &cur_job.needs {
                let Some(up_idx) = jobs.iter().position(|j| j.id == dep.job_id) else {
                    continue;
                };
                let same_group =
                    cur_job.group_key.is_some() && cur_job.group_key == jobs[up_idx].group_key;
                let refs_up = job_references_upstream_job(&cur_job, &dep.job_id);
                if same_group || refs_up {
                    if !jobs[up_idx].enabled {
                        jobs[up_idx].enabled = true;
                        changed.push(dep.job_id.clone());
                    }
                    if visited.insert(dep.job_id.clone()) {
                        queue.push_back(dep.job_id.clone());
                    }
                }
            }
        }
    } else {
        // 1. 向下级联禁用依赖当前节点且同 group_key 或引用其输出的下游节点。
        let mut disabled_queue = VecDeque::new();
        let mut seed_disabled = Vec::new();
        disabled_queue.push_back(job_id.to_owned());
        seed_disabled.push(job_id.to_owned());
        while let Some(cur_id) = disabled_queue.pop_front() {
            let cur_group = jobs
                .iter()
                .find(|j| j.id == cur_id)
                .and_then(|j| j.group_key.clone());
            let mut newly_disabled = Vec::new();
            for j in jobs.iter_mut() {
                if !j.enabled || !j.needs.iter().any(|d| d.job_id == cur_id) {
                    continue;
                }
                let same_group = cur_group.is_some() && cur_group == j.group_key;
                let refs_cur = job_references_upstream_job(j, &cur_id);
                if same_group || refs_cur {
                    j.enabled = false;
                    newly_disabled.push(j.id.clone());
                }
            }
            for nid in newly_disabled {
                changed.push(nid.clone());
                seed_disabled.push(nid.clone());
                disabled_queue.push_back(nid);
            }
        }
        // 2. 向上回收不再被任何已启用节点依赖的同 group_key 生产上游。
        let mut up_queue: VecDeque<String> = seed_disabled.into_iter().collect();
        while let Some(cur_id) = up_queue.pop_front() {
            let Some(cur_job) = jobs.iter().find(|j| j.id == cur_id).cloned() else {
                continue;
            };
            let Some(ref cur_group) = cur_job.group_key else {
                continue;
            };
            for dep in &cur_job.needs {
                let Some(up_idx) = jobs.iter().position(|j| j.id == dep.job_id) else {
                    continue;
                };
                if !jobs[up_idx].enabled
                    || jobs[up_idx].group_key.as_deref() != Some(cur_group.as_str())
                {
                    continue;
                }
                let still_needed = jobs
                    .iter()
                    .any(|j| j.enabled && j.needs.iter().any(|d| d.job_id == dep.job_id));
                if !still_needed {
                    jobs[up_idx].enabled = false;
                    changed.push(dep.job_id.clone());
                    up_queue.push_back(dep.job_id.clone());
                }
            }
        }
    }
    changed
}

/// 批量启用或禁用属于指定逻辑组件分组 `group_key` 的全部节点。
pub fn set_group_enabled(jobs: &mut [JobSpec], group_key: &str, enabled: bool) -> usize {
    let mut updated = 0usize;
    for j in jobs {
        if j.group_key.as_deref() == Some(group_key) && j.enabled != enabled {
            j.enabled = enabled;
            updated += 1;
        }
    }
    updated
}

/// 按 `(order, orig_idx)` 稳定排序阶段列。
pub fn ordered_stages(stages: &[StageSpec]) -> Vec<StageSpec> {
    let mut indexed: Vec<(usize, &StageSpec)> = stages.iter().enumerate().collect();
    indexed.sort_by_key(|(idx, s)| (s.order, *idx));
    indexed.into_iter().map(|(_, s)| s.clone()).collect()
}

/// 将列级同步栅栏（方案 C）编译为等效 DAG 前置边（仅作用于传入的活跃节点集合）。
/// - `barrier == false`：流式推进，不添加跨列隐式边；
/// - `barrier == true`：本列所有节点等待前面各列汇聚点（sink 节点；若内部成环则回退全部节点以保留环检测）全部成功。
pub fn compile_effective_jobs(stages: &[StageSpec], jobs: &[JobSpec]) -> Vec<JobSpec> {
    if stages.is_empty() || jobs.is_empty() {
        return jobs.to_vec();
    }
    let cols = ordered_stages(stages);
    let mut stage_rank: BTreeMap<&str, usize> = BTreeMap::new();
    for (r, st) in cols.iter().enumerate() {
        stage_rank.insert(st.id.as_str(), r);
    }

    let mut out = jobs.to_vec();
    let mut jobs_by_rank: Vec<Vec<usize>> = vec![Vec::new(); cols.len()];
    for (idx, job) in out.iter().enumerate() {
        if let Some(sid) = job.stage_id.as_deref()
            && let Some(&r) = stage_rank.get(sid)
        {
            jobs_by_rank[r].push(idx);
        }
    }

    for r in 0..cols.len() {
        if !cols[r].barrier || jobs_by_rank[r].is_empty() {
            continue;
        }
        let earlier: BTreeSet<usize> = jobs_by_rank[..r].iter().flatten().copied().collect();
        if earlier.is_empty() {
            continue;
        }
        let earlier_ids: BTreeMap<&str, usize> =
            earlier.iter().map(|&i| (out[i].id.as_str(), i)).collect();
        let mut has_later_in_earlier = BTreeSet::new();
        for &v in &earlier {
            for dep in &out[v].needs {
                if let Some(&u) = earlier_ids.get(dep.job_id.as_str())
                    && u != v
                {
                    has_later_in_earlier.insert(u);
                }
            }
        }
        let sinks: Vec<usize> = earlier
            .iter()
            .copied()
            .filter(|i| !has_later_in_earlier.contains(i))
            .collect();
        let barrier_preds: Vec<usize> = if sinks.is_empty() {
            earlier.into_iter().collect()
        } else {
            sinks
        };
        let pred_ids: Vec<String> = barrier_preds
            .into_iter()
            .map(|i| out[i].id.clone())
            .collect();
        for &dst_idx in &jobs_by_rank[r] {
            let dst_id = out[dst_idx].id.clone();
            for pid in &pred_ids {
                if pid != &dst_id && !out[dst_idx].needs.iter().any(|d| &d.job_id == pid) {
                    out[dst_idx].needs.push(JobDependency {
                        job_id: pid.clone(),
                        trigger: DependencyTrigger::OnSuccess,
                    });
                }
            }
        }
    }
    out
}

/// 校验考虑阶段列同步栅栏后的完整流水线 DAG 合法性。
pub fn validate_pipeline_dag(
    stages: &[StageSpec],
    jobs: &[JobSpec],
) -> Result<DagAnalysis, DagError> {
    let effective = compile_effective_jobs(stages, jobs);
    validate_dag(&effective)
}

/// 在考虑阶段列同步栅栏的情况下毫秒级判断新增依赖边是否构成环路。
pub fn would_create_cycle_with_stages(
    stages: &[StageSpec],
    jobs: &[JobSpec],
    from_job_id: &str,
    to_job_id: &str,
) -> bool {
    let effective = compile_effective_jobs(stages, jobs);
    would_create_cycle(&effective, from_job_id, to_job_id)
}

/// 在考虑阶段列同步栅栏的情况下计算断点续跑节点集合。
pub fn compute_resume_set_with_stages(
    stages: &[StageSpec],
    jobs: &[JobSpec],
    prior: &RunRecordV2,
) -> BTreeSet<String> {
    let effective = compile_effective_jobs(stages, jobs);
    compute_resume_set(&effective, prior)
}

/// 按「服务行 × 阶段列」矩阵整齐排布坐标（未定义阶段列时回退传统拓扑自动布局）。
pub fn auto_layout_pipeline_with_stages(stages: &[StageSpec], jobs: &mut [JobSpec]) {
    if stages.is_empty() || jobs.is_empty() {
        auto_layout_pipeline(jobs);
        return;
    }
    let cols = ordered_stages(stages);
    let mut col_map: BTreeMap<&str, usize> = BTreeMap::new();
    for (ci, st) in cols.iter().enumerate() {
        col_map.insert(st.id.as_str(), ci);
    }

    // 统计行分组与排序优先级（后端优先 → 普通服务 → WGT 更新包 → 无分组全局任务）。
    let mut row_priority: BTreeMap<String, (u8, usize)> = BTreeMap::new();
    for (idx, job) in jobs.iter().enumerate() {
        let rk = job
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
        let is_wgt = rk.ends_with("-wgt")
            || job.steps.iter().any(|s| {
                matches!(s.kind, StepKind::ArchivePack(ref p) if p.format == super::model::ArchiveFormat::Wgt)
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
        row_priority
            .entry(rk)
            .and_modify(|e| {
                e.0 = e.0.min(prio);
                e.1 = e.1.min(idx);
            })
            .or_insert((prio, idx));
    }
    let mut rows: Vec<(String, u8, usize)> = row_priority
        .into_iter()
        .map(|(k, (p, i))| (k, p, i))
        .collect();
    rows.sort_by_key(|(k, p, i)| (*p, *i, k.clone()));
    let row_map: BTreeMap<String, usize> = rows
        .into_iter()
        .enumerate()
        .map(|(ri, (k, _, _))| (k, ri))
        .collect();

    // 第一遍统计每个单元格节点数与每条服务行最大垂直槽位，避免同格多节点叠压。
    let mut cell_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut row_slots = vec![1usize; row_map.len().max(1)];
    let mut job_coords: Vec<(usize, usize)> = Vec::with_capacity(jobs.len());
    for job in jobs.iter() {
        let col_idx = job
            .stage_id
            .as_deref()
            .and_then(|sid| col_map.get(sid).copied())
            .unwrap_or(cols.len());
        let rk = job
            .group_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| job.id.clone());
        let row_idx = row_map.get(&rk).copied().unwrap_or(0);
        let slot = cell_counts.entry((col_idx, row_idx)).or_insert(0);
        *slot += 1;
        if let Some(max_slot) = row_slots.get_mut(row_idx) {
            *max_slot = (*max_slot).max(*slot);
        }
        job_coords.push((col_idx, row_idx));
    }

    let col_gap = 316.0_f32;
    let slot_gap = 128.0_f32;
    let row_extra_gap = 18.0_f32;
    let start_x = 48.0_f32;
    let mut row_start_y = vec![64.0_f32; row_map.len().max(1)];
    for r in 1..row_start_y.len() {
        row_start_y[r] = row_start_y[r - 1] + row_slots[r - 1] as f32 * slot_gap + row_extra_gap;
    }

    let mut cell_placed: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for (job, (col_idx, row_idx)) in jobs.iter_mut().zip(job_coords) {
        let stack = cell_placed.entry((col_idx, row_idx)).or_insert(0);
        let y = row_start_y.get(row_idx).copied().unwrap_or(64.0) + (*stack as f32) * slot_gap;
        *stack += 1;
        job.ui_pos = Some(CanvasPos {
            x: start_x + col_idx as f32 * col_gap,
            y,
        });
    }
}

/// 将指定节点移动到目标阶段列（及可选服务行 `group_key`），自动执行含栅栏防环校验。
pub fn move_job_to_stage(
    stages: &[StageSpec],
    jobs: &mut [JobSpec],
    job_id: &str,
    target_stage_id: Option<String>,
    target_group_key: Option<Option<String>>,
) -> Result<(), DagError> {
    let Some(pos) = jobs.iter().position(|j| j.id == job_id) else {
        return Err(DagError {
            message: format!("未找到要移动的节点：{job_id}"),
        });
    };
    if let Some(ref sid) = target_stage_id
        && !stages.is_empty()
        && !stages.iter().any(|s| &s.id == sid)
    {
        return Err(DagError {
            message: format!("目标阶段列不存在：{sid}"),
        });
    }
    let mut candidate = jobs.to_vec();
    candidate[pos].stage_id = target_stage_id;
    if let Some(gk) = target_group_key {
        candidate[pos].group_key = gk;
    }
    validate_pipeline_dag(stages, &candidate)?;
    jobs.clone_from_slice(&candidate);
    auto_layout_pipeline_with_stages(stages, jobs);
    Ok(())
}

/// 判断节点在迁移升级为 4 列矩阵前是否属于后端服务角色（纯通用规则，零客户名硬编码）。
fn is_backend_like_job(job: &JobSpec, all_jobs: &[JobSpec]) -> bool {
    if matches!(
        job.lane_id.as_deref(),
        Some("backend" | "deploy-backend" | "infra" | "deploy-infra")
    ) || matches!(
        job.stage_id.as_deref(),
        Some("deploy-backend" | "deploy-infra")
    ) {
        return true;
    }
    if job.steps.iter().any(|s| {
        matches!(
            &s.kind,
            StepKind::Command(c) if c.argv.iter().any(|a| a.contains("mvn") || a.contains("gradle"))
        ) || matches!(
            &s.kind,
            StepKind::ArtifactVerify(v) if v.artifact_path.contains(".jar")
        )
    }) {
        return true;
    }
    if job.artifacts.iter().any(|a| a.path.contains(".jar")) {
        return true;
    }
    let is_wgt = job.id.ends_with("-wgt")
        || job.id.contains("-wgt-")
        || job
            .group_key
            .as_deref()
            .is_some_and(|g| g.ends_with("-wgt"));
    if is_wgt {
        return false;
    }
    let my_group = job.group_key.as_deref().unwrap_or(job.id.as_str());
    all_jobs.iter().any(|other| {
        let other_group = other.group_key.as_deref().unwrap_or(other.id.as_str());
        other_group != my_group
            && other.needs.iter().any(|d| d.job_id == job.id)
            && !job_references_upstream_job(other, &job.id)
    })
}

/// 一键将旧版 1 段复合或 2 段流水线升级为方案 C 标准 4 列并行矩阵：
/// `1. 构建 (流式)` → `2. 上传 (流式)` → `3. 后端部署 (栅栏)` → `4. 其他端部署 (栅栏)`。
/// 同时解除默认 `ssh:*`/`api:*` 串行锁并清理已被阶段栅栏替代的冗余跨服务部署依赖边。
pub fn upgrade_pipeline_to_matrix_stages(pipeline: &mut PipelineSpec) -> usize {
    let mut changes = 0usize;
    // 1. 拆分前先识别后端角色组件键。
    let mut backend_groups = BTreeSet::new();
    for j in &pipeline.jobs {
        if is_backend_like_job(j, &pipeline.jobs) {
            let gk = j
                .group_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| j.id.clone());
            backend_groups.insert(gk);
        }
    }

    // 2. 在补齐默认阶段前记录既有阶段列，以便保留用户已自定义/手工调整的阶段归属。
    let existing_stage_ids: BTreeSet<String> =
        pipeline.stages.iter().map(|s| s.id.clone()).collect();
    if pipeline.stages.is_empty() {
        pipeline.stages = default_matrix_stages();
        changes += 1;
    } else {
        let defaults = default_matrix_stages();
        for def in defaults {
            if !pipeline.stages.iter().any(|s| s.id == def.id) {
                pipeline.stages.push(def);
                changes += 1;
            }
        }
    }

    // 3. 拆分 SSH 复合/2 段节点为 3 段（build -> upload -> deploy），拆分 WGT 复合节点为 2 段（build -> publish）。
    let mut newly_split_ids = BTreeSet::new();
    for mode in [
        JobSplitMode::BuildUploadDeployThreeStage,
        JobSplitMode::BuildUploadAndDeploy,
    ] {
        let targets: Vec<String> = pipeline
            .jobs
            .iter()
            .filter(|j| can_split_job(j, mode))
            .map(|j| j.id.clone())
            .collect();
        for tid in targets {
            if let Ok(created) = split_job_in_pipeline(&mut pipeline.jobs, &tid, mode) {
                changes += 1;
                for cid in created {
                    newly_split_ids.insert(cid);
                }
            }
        }
    }
    changes += clear_default_resource_groups(&mut pipeline.jobs);

    // 4. 按节点实际步骤角色分配 `stage_id` 与补齐 `group_key`（保留既有自定义列归属，保证幂等）。
    for j in &mut pipeline.jobs {
        let has_cmd = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::Command(_)));
        let has_pack = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::ArchivePack(_)));
        let has_upload = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::SshUpload(_)));
        let has_exec = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::SshExec(_)));
        let has_http = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::HttpRequest(_)));
        let has_gate = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::ApprovalGate(_)));
        let has_local_script = j
            .steps
            .iter()
            .any(|s| matches!(s.kind, StepKind::LocalScript(_)));

        let gk = j
            .group_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                j.id.strip_suffix("-build")
                    .or_else(|| j.id.strip_suffix("-upload"))
                    .or_else(|| j.id.strip_suffix("-deploy"))
                    .or_else(|| j.id.strip_suffix("-publish"))
                    .unwrap_or(&j.id)
                    .to_owned()
            });
        if j.group_key.is_none() {
            j.group_key = Some(gk.clone());
        }

        let preserve_existing_stage = !newly_split_ids.contains(&j.id)
            && j.stage_id
                .as_deref()
                .is_some_and(|sid| existing_stage_ids.contains(sid));
        if preserve_existing_stage {
            continue;
        }

        let target_stage = if has_exec && !has_cmd && !has_upload {
            if backend_groups.contains(&gk)
                || matches!(
                    j.lane_id.as_deref(),
                    Some("backend" | "deploy-backend" | "infra" | "deploy-infra")
                )
            {
                "deploy-backend"
            } else {
                "deploy-other"
            }
        } else if has_upload && !has_cmd && !has_pack {
            "upload"
        } else if (has_http || has_gate || has_local_script) && !has_cmd && !has_pack {
            "deploy-other"
        } else {
            "build"
        };
        if j.stage_id.as_deref() != Some(target_stage) {
            j.stage_id = Some(target_stage.to_owned());
            changes += 1;
        }
    }

    // 5. 若 `deploy-other` 已启用栅栏，移除冗余的跨服务非数据引用 `backend-deploy -> other-deploy` 边，
    //    确保后续将任意服务拖拽到其他部署列或互换部署列时绝不会产生幽灵环路。
    let other_has_barrier = pipeline
        .stages
        .iter()
        .any(|s| s.id == "deploy-other" && s.barrier);
    if other_has_barrier {
        let backend_deploy_ids: BTreeMap<String, Option<String>> = pipeline
            .jobs
            .iter()
            .filter(|j| j.stage_id.as_deref() == Some("deploy-backend"))
            .map(|j| (j.id.clone(), j.group_key.clone()))
            .collect();
        for j in &mut pipeline.jobs {
            if j.stage_id.as_deref() != Some("deploy-other") {
                continue;
            }
            let my_group = j.group_key.clone();
            let refs_snapshot = j.clone();
            let before = j.needs.len();
            j.needs.retain(|d| {
                let Some(be_group) = backend_deploy_ids.get(&d.job_id) else {
                    return true;
                };
                let same_group = my_group.is_some() && my_group == *be_group;
                same_group || job_references_upstream_job(&refs_snapshot, &d.job_id)
            });
            changes += before.saturating_sub(j.needs.len());
        }
    }

    auto_layout_pipeline_with_stages(&pipeline.stages, &mut pipeline.jobs);
    changes
}
