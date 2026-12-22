//! 通用 CI/CD 流水线阶段分级、拓扑依赖调度（DAG 波次）与 `mise.toml` 编排导出。
//! 本模块纯内存计算，零 I/O 与外部子进程依赖，不包含任何客户名或固定业务仓特例。

use super::{CicdTargetConfig, CicdWorkspaceConfig, DeployEnv};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque},
    path::Path,
};

/// 目标在发布阶段（CD）的通用角色分级。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployStage {
    /// 根据产物后缀、构建命令与部署参数自动推断阶段（未命中时保持中立序位）。
    #[default]
    Auto,
    /// 基础设施或前置依赖（如配置、迁移、基础中间件）。
    Infra,
    /// 后端服务（API / JAR / 服务进程）。
    Backend,
    /// 前端应用（Web / H5 / 客户端静态包）。
    Frontend,
    /// 后置任务（如通知、缓存预热、冒烟检查）。
    Post,
}

impl DeployStage {
    /// 全部可选枚举值（供界面分段控件顺序展示）。
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Infra,
        Self::Backend,
        Self::Frontend,
        Self::Post,
    ];

    /// 完整中文阶段名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动识别",
            Self::Infra => "基础设施",
            Self::Backend => "后端服务",
            Self::Frontend => "前端应用",
            Self::Post => "后置任务",
        }
    }

    /// 紧凑中文短标签（用于目标行徽章与波次摘要）。
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Infra => "前置",
            Self::Backend => "后端",
            Self::Frontend => "前端",
            Self::Post => "后置",
        }
    }

    /// 阶段默认排序权重（数值越小越优先）。
    pub fn rank(self) -> u8 {
        match self {
            Self::Infra => 10,
            Self::Backend => 20,
            Self::Auto => 25,
            Self::Frontend => 30,
            Self::Post => 40,
        }
    }
}

/// 拓扑分层后的单个执行波次。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionWave {
    /// 波次序号（从 1 开始）。
    pub wave_index: usize,
    /// 波次中文摘要标签（如 `"后端服务"` 或 `"基础设施 / 后端服务"`）。
    pub stage_label: String,
    /// 属于本波次的目标下标列表（引用传入切片下标）。
    pub target_indices: Vec<usize>,
}

/// 拓扑排序与分层后的完整执行计划。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelinePlan {
    /// 按依赖与阶段优先级展开的确定性执行下标序列。
    pub ordered_indices: Vec<usize>,
    /// 按最长依赖路径分层的波次清单（用于展示与日志摘要）。
    pub waves: Vec<ExecutionWave>,
    /// 当前选中集合外而被忽略的显式依赖 `(目标标签, 未选中依赖 ID)`。
    pub ignored_unselected_deps: Vec<(String, String)>,
}

/// 提取命令首项的可执行文件基名（小写）。
fn cmd_bin_lower(cmd: &[String]) -> String {
    cmd.first()
        .and_then(|s| Path::new(s).file_name().and_then(|n| n.to_str()))
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// 计算目标实际生效的发布阶段（显式设置优先，否则按通用技术栈特征推断）。
pub fn effective_deploy_stage(target: &CicdTargetConfig) -> DeployStage {
    if target.deploy_stage != DeployStage::Auto {
        return target.deploy_stage;
    }

    let art = target.artifact_path.trim().to_ascii_lowercase();
    let bin = cmd_bin_lower(&target.build_cmd);
    let key = target.deploy_target_key.trim().to_ascii_lowercase();
    let has_arg = |needle: &str| {
        target
            .remote_script_args_override
            .iter()
            .any(|a| a.eq_ignore_ascii_case(needle))
    };

    if art.ends_with(".jar")
        || art.ends_with(".war")
        || matches!(
            bin.as_str(),
            "mvn" | "mvnw" | "gradle" | "gradlew" | "cargo" | "go"
        )
        || matches!(
            key.as_str(),
            "backend" | "server" | "api" | "service" | "jar"
        )
        || has_arg("jar")
        || has_arg("backend")
    {
        return DeployStage::Backend;
    }

    if target.package_as_zip
        || art.contains("dist")
        || art.contains("h5")
        || art.contains("out")
        || art.contains("unpackage")
        || art.ends_with(".zip")
        || matches!(bin.as_str(), "pnpm" | "npm" | "yarn" | "vite")
        || has_arg("frontend")
        || has_arg("web")
    {
        return DeployStage::Frontend;
    }

    DeployStage::Auto
}

/// 判断从 `src` 沿有向邻接表是否可达 `dst`（用于避免阶段闸门与显式反向依赖造环）。
fn is_reachable(adj: &[BTreeSet<usize>], src: usize, dst: usize) -> bool {
    if src == dst {
        return true;
    }
    let mut visited = vec![false; adj.len()];
    let mut queue = VecDeque::new();
    visited[src] = true;
    queue.push_back(src);
    while let Some(cur) = queue.pop_front() {
        for &next in &adj[cur] {
            if next == dst {
                return true;
            }
            if !visited[next] {
                visited[next] = true;
                queue.push_back(next);
            }
        }
    }
    false
}

/// 用三色 DFS 检测有向图环路，返回环路节点下标序列（首尾闭合）。
fn find_cycle_indices(adj: &[BTreeSet<usize>]) -> Option<Vec<usize>> {
    // 0 = 未访问, 1 = 访问栈中, 2 = 已完成
    fn dfs(
        node: usize,
        adj: &[BTreeSet<usize>],
        state: &mut [u8],
        stack: &mut Vec<usize>,
    ) -> Option<Vec<usize>> {
        state[node] = 1;
        stack.push(node);
        for &next in &adj[node] {
            if state[next] == 1 {
                if let Some(pos) = stack.iter().position(|&x| x == next) {
                    let mut cycle = stack[pos..].to_vec();
                    cycle.push(next);
                    return Some(cycle);
                }
                return Some(vec![node, next, node]);
            }
            if state[next] == 0
                && let Some(cycle) = dfs(next, adj, state, stack)
            {
                return Some(cycle);
            }
        }
        stack.pop();
        state[node] = 2;
        None
    }

    let mut state = vec![0u8; adj.len()];
    let mut stack = Vec::new();
    for i in 0..adj.len() {
        if state[i] == 0
            && let Some(cycle) = dfs(i, adj, &mut state, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

/// 将环路下标序列格式化为可读中文错误说明。
fn format_cycle_error(kind: &str, targets: &[&CicdTargetConfig], cycle: &[usize]) -> String {
    let path = cycle
        .iter()
        .map(|&idx| targets[idx].label.as_str())
        .collect::<Vec<_>>()
        .join(" → ");
    format!("检测到{kind}循环依赖：{path}")
}

/// 生成波次展示标签。
fn wave_stage_label(targets: &[&CicdTargetConfig], indices: &[usize]) -> String {
    let mut labels = Vec::new();
    let mut seen = BTreeSet::new();
    for &idx in indices {
        let st = effective_deploy_stage(targets[idx]);
        if seen.insert(st) {
            labels.push(st.label());
        }
    }
    if labels.is_empty() {
        "默认".into()
    } else {
        labels.join(" / ")
    }
}

/// 执行带优先级最小堆的 Kahn 拓扑排序与波次分层。
fn build_plan_from_graph(
    targets: &[&CicdTargetConfig],
    adj: &[BTreeSet<usize>],
    kind: &str,
    prioritize_by_stage: bool,
    ignored_unselected_deps: Vec<(String, String)>,
) -> Result<PipelinePlan, String> {
    let n = targets.len();
    let mut indegree = vec![0usize; n];
    for edges in adj {
        for &v in edges {
            indegree[v] += 1;
        }
    }

    let priority_key = |idx: usize| -> (u8, i32, usize) {
        let stage_rank = if prioritize_by_stage {
            effective_deploy_stage(targets[idx]).rank()
        } else {
            0
        };
        (stage_rank, targets[idx].deploy_order, idx)
    };

    let mut heap: BinaryHeap<Reverse<(u8, i32, usize)>> = BinaryHeap::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            heap.push(Reverse(priority_key(idx)));
        }
    }

    let mut ordered_indices = Vec::with_capacity(n);
    let mut depth = vec![0usize; n];
    while let Some(Reverse((_, _, u))) = heap.pop() {
        ordered_indices.push(u);
        for &v in &adj[u] {
            let next_depth = depth[u] + 1;
            if next_depth > depth[v] {
                depth[v] = next_depth;
            }
            indegree[v] = indegree[v].saturating_sub(1);
            if indegree[v] == 0 {
                heap.push(Reverse(priority_key(v)));
            }
        }
    }

    if ordered_indices.len() != n {
        if let Some(cycle) = find_cycle_indices(adj) {
            return Err(format_cycle_error(kind, targets, &cycle));
        }
        return Err(format!("检测到{kind}依赖图无法完成拓扑排序"));
    }

    let mut buckets: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &idx in &ordered_indices {
        buckets.entry(depth[idx]).or_default().push(idx);
    }
    let mut waves = Vec::with_capacity(buckets.len());
    for (pos, (_, mut indices)) in buckets.into_iter().enumerate() {
        indices.sort_by_key(|&idx| priority_key(idx));
        waves.push(ExecutionWave {
            wave_index: pos + 1,
            stage_label: wave_stage_label(targets, &indices),
            target_indices: indices,
        });
    }

    Ok(PipelinePlan {
        ordered_indices,
        waves,
        ignored_unselected_deps,
    })
}

/// 构造目标 ID 到下标映射，并填充显式依赖边。
fn build_explicit_graph(
    targets: &[&CicdTargetConfig],
    deps_of: impl Fn(&CicdTargetConfig) -> &[String],
) -> (Vec<BTreeSet<usize>>, Vec<(String, String)>) {
    let n = targets.len();
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, t) in targets.iter().enumerate() {
        id_to_idx.insert(t.id.as_str(), idx);
    }
    let mut adj = vec![BTreeSet::new(); n];
    let mut ignored = Vec::new();
    for (idx, t) in targets.iter().enumerate() {
        for raw_dep in deps_of(t) {
            let dep = raw_dep.trim();
            if dep.is_empty() {
                continue;
            }
            if let Some(&dep_idx) = id_to_idx.get(dep) {
                adj[dep_idx].insert(idx);
            } else {
                ignored.push((t.label.clone(), dep.to_owned()));
            }
        }
    }
    (adj, ignored)
}

/// 解析发布阶段（CD）的拓扑依赖与阶段闸门执行计划。
pub fn resolve_deploy_plan(
    targets: &[&CicdTargetConfig],
    enforce_backend_before_frontend: bool,
) -> Result<PipelinePlan, String> {
    let (mut adj, ignored) = build_explicit_graph(targets, |t| &t.deploy_depends_on);
    if let Some(cycle) = find_cycle_indices(&adj) {
        return Err(format_cycle_error("发布", targets, &cycle));
    }

    if enforce_backend_before_frontend {
        let strict_tiers = [
            DeployStage::Infra,
            DeployStage::Backend,
            DeployStage::Frontend,
            DeployStage::Post,
        ];
        let mut non_empty_tiers: Vec<Vec<usize>> = Vec::new();
        for tier in strict_tiers {
            let members: Vec<usize> = targets
                .iter()
                .enumerate()
                .filter(|(_, t)| effective_deploy_stage(t) == tier)
                .map(|(idx, _)| idx)
                .collect();
            if !members.is_empty() {
                non_empty_tiers.push(members);
            }
        }
        // 在相邻非空阶段层级间追加隐式闸门；若已有显式反向依赖路径则跳过，避免制造假环。
        for pair in non_empty_tiers.windows(2) {
            for &prev in &pair[0] {
                for &next in &pair[1] {
                    if !is_reachable(&adj, next, prev) {
                        adj[prev].insert(next);
                    }
                }
            }
        }
    }

    build_plan_from_graph(targets, &adj, "发布", true, ignored)
}

/// 解析构建阶段（CI）的依赖与优先级计划（不跨阶段阻塞，但默认优先调度后端等关键路径目标）。
pub fn resolve_build_plan(
    targets: &[&CicdTargetConfig],
    enforce_backend_before_frontend: bool,
) -> Result<PipelinePlan, String> {
    let (adj, ignored) = build_explicit_graph(targets, |t| &t.build_depends_on);
    if let Some(cycle) = find_cycle_indices(&adj) {
        return Err(format_cycle_error("构建", targets, &cycle));
    }
    build_plan_from_graph(
        targets,
        &adj,
        "构建",
        enforce_backend_before_frontend,
        ignored,
    )
}

/// 格式化单行发布波次摘要文本（供日志与确认弹窗复用）。
pub fn format_plan_waves_summary(targets: &[&CicdTargetConfig], plan: &PipelinePlan) -> String {
    plan.waves
        .iter()
        .map(|wave| {
            let names = wave
                .target_indices
                .iter()
                .map(|&idx| targets[idx].label.as_str())
                .collect::<Vec<_>>()
                .join("、");
            format!("Wave {} [{}]: {}", wave.wave_index, wave.stage_label, names)
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

/// 将任意字符串转义为安全的 TOML 双引号字面量。
fn toml_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 将工作区原生 CI/CD 编排导出为标准 `mise.toml` 任务模板（绝不包含任何凭据或密码）。
pub fn generate_mise_pipeline_toml(cfg: &CicdWorkspaceConfig, env: Option<&DeployEnv>) -> String {
    let mut lines = Vec::new();
    lines
        .push("# 由 GitSpace 导出的标准 mise.toml 流水线任务编排模板（不含任何密码或密钥）".into());
    lines.push("# 使用示例：mise run pipeline:build  |  mise run pipeline:deploy".into());
    lines.push(String::new());

    if cfg.targets.is_empty() {
        lines.push("# 当前工作区尚无已配置目标".into());
        return lines.join("\n");
    }

    let refs: Vec<&CicdTargetConfig> = cfg.targets.iter().collect();
    let id_set: BTreeSet<&str> = cfg.targets.iter().map(|t| t.id.as_str()).collect();
    let env_id = env.map_or("test", |e| e.id.as_str());
    let deploy_script_hint = env
        .and_then(|e| e.deploy_script.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut build_task_names = Vec::new();
    let mut deploy_task_names = Vec::new();

    // 按阶段与依赖拓扑导出，便于人工阅读。
    let deploy_order = resolve_deploy_plan(&refs, cfg.enforce_backend_before_frontend)
        .map(|p| p.ordered_indices)
        .unwrap_or_else(|_| (0..cfg.targets.len()).collect());

    // 计算阶段闸门隐式依赖映射（仅用于导出标准 mise depends）。
    let mut implicit_deploy_deps: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    if cfg.enforce_backend_before_frontend {
        let tiers = [
            DeployStage::Infra,
            DeployStage::Backend,
            DeployStage::Frontend,
            DeployStage::Post,
        ];
        let mut non_empty: Vec<Vec<usize>> = Vec::new();
        for tier in tiers {
            let members: Vec<usize> = refs
                .iter()
                .enumerate()
                .filter(|(_, t)| effective_deploy_stage(t) == tier)
                .map(|(i, _)| i)
                .collect();
            if !members.is_empty() {
                non_empty.push(members);
            }
        }
        for pair in non_empty.windows(2) {
            for &next in &pair[1] {
                let entry = implicit_deploy_deps.entry(next).or_default();
                for &prev in &pair[0] {
                    entry.push(format!("deploy:{}", refs[prev].id));
                }
            }
        }
    }

    for idx in deploy_order {
        let t = &cfg.targets[idx];
        let build_task = format!("build:{}", t.id);
        let deploy_task = format!("deploy:{}", t.id);
        let stage = effective_deploy_stage(t);
        build_task_names.push(build_task.clone());
        deploy_task_names.push(deploy_task.clone());

        let build_deps: Vec<String> = t
            .build_depends_on
            .iter()
            .filter(|d| id_set.contains(d.as_str()))
            .map(|d| toml_quote(&format!("build:{d}")))
            .collect();
        let build_run = if t.build_cmd.is_empty() {
            format!("echo '请为 {} 补充构建命令'", t.label)
        } else {
            format!("cd {} && {}", t.repo_rel, t.build_cmd.join(" "))
        };

        lines.push(format!("[tasks.{}]", toml_quote(&build_task)));
        lines.push(format!(
            "description = {}",
            toml_quote(&format!("构建 {} ({})", t.label, stage.short_label()))
        ));
        if !build_deps.is_empty() {
            lines.push(format!("depends = [{}]", build_deps.join(", ")));
        }
        lines.push(format!("run = {}", toml_quote(&build_run)));
        lines.push(String::new());

        let mut dep_seen = BTreeSet::new();
        let mut dep_items = Vec::new();
        for d in &t.deploy_depends_on {
            if id_set.contains(d.as_str()) {
                let name = format!("deploy:{d}");
                if dep_seen.insert(name.clone()) {
                    dep_items.push(toml_quote(&name));
                }
            }
        }
        if let Some(imps) = implicit_deploy_deps.get(&idx) {
            for imp in imps {
                if dep_seen.insert(imp.clone()) {
                    dep_items.push(toml_quote(imp));
                }
            }
        }

        let deploy_run = if !t.deploy_cmd_override.is_empty() {
            t.deploy_cmd_override
                .join(" ")
                .replace("{env}", env_id)
                .replace("{target}", &t.deploy_target_key)
        } else if let Some(script) = deploy_script_hint {
            format!(
                "{script} {env_id} {} {}",
                t.deploy_target_key, t.artifact_path
            )
        } else {
            format!(
                "echo '请为 {}（阶段：{}）补充部署命令'",
                t.label,
                stage.label()
            )
        };

        lines.push(format!("[tasks.{}]", toml_quote(&deploy_task)));
        lines.push(format!(
            "description = {}",
            toml_quote(&format!("发布 {} ({})", t.label, stage.short_label()))
        ));
        if !dep_items.is_empty() {
            lines.push(format!("depends = [{}]", dep_items.join(", ")));
        }
        lines.push(format!("run = {}", toml_quote(&deploy_run)));
        lines.push(String::new());
    }

    let build_agg = build_task_names
        .iter()
        .map(|s| toml_quote(s))
        .collect::<Vec<_>>()
        .join(", ");
    let deploy_agg = deploy_task_names
        .iter()
        .map(|s| toml_quote(s))
        .collect::<Vec<_>>()
        .join(", ");

    lines.push("[tasks.\"pipeline:build\"]".into());
    lines.push("description = \"按依赖编排构建全部目标\"".into());
    lines.push(format!("depends = [{build_agg}]"));
    lines.push("run = \"echo 'pipeline:build done'\"".into());
    lines.push(String::new());

    lines.push("[tasks.\"pipeline:deploy\"]".into());
    lines.push("description = \"按阶段与依赖闸门编排发布全部目标\"".into());
    lines.push(format!("depends = [{deploy_agg}]"));
    lines.push("run = \"echo 'pipeline:deploy done'\"".into());

    lines.join("\n")
}
