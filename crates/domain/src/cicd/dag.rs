//! 纯内存 DAG 校验、成环检测、子图裁剪、断点续跑集合计算与分层自动布局。

use super::model::{CanvasPos, JobSpec, JobStatus, RunRecordV2};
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
                if status_map.contains_key(nxt)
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
    let col_gap = 290.0_f32;
    let row_gap = 124.0_f32;
    let start_x = 48.0_f32;
    let start_y = 44.0_f32;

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
