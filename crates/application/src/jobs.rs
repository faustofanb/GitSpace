//! 任务执行编排。图内安装沿用已有任务树收据，其余节点按当前输入逐次批准。
use crate::{
    documents::Page,
    invalid,
    policy::Fingerprint,
    review::ReviewPort,
    trees::{Step, TreePlan, preview_tree, task_for},
};
use gitspace_domain::{
    documents::Workflow,
    history::work_path,
    jobs::{self, Job, Kind, State},
    trees::Binding,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::Arc,
    time::SystemTime,
};
use uuid::Uuid;

/// 机器可定位的单行诊断。目录仅限原任务树下的相对路径。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// 检出内的文件。
    pub path: PathBuf,
    /// 从 1 开始。
    pub line: usize,
    /// 从 1 开始的字符列。
    pub column: usize,
}
impl Location {
    /// 只接受精确的 file:line:column，绝不把任意日志片段当成文件。
    pub fn parse(line: &str) -> Option<Self> {
        for token in line.split_whitespace() {
            let mut parts = token.trim_matches(['(', ')', ',', ':']).rsplitn(3, ':');
            let (Some(col), Some(row), Some(path)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(column), Ok(line)) = (col.parse(), row.parse()) else {
                continue;
            };
            let path = PathBuf::from(path);
            if line > 0
                && column > 0
                && work_path(&path)
                && !path.to_string_lossy().contains([':', '\\'])
                && gitspace_domain::review::snapshot_allowed(&path, &[], 1)
            {
                return Some(Self { path, line, column });
            }
        }
        None
    }
    /// 超出范围时留在日志，不跳到相邻文件或行。
    pub fn offset(&self, text: &str) -> Option<usize> {
        let mut lines = text.split_inclusive('\n');
        let mut offset = 0;
        for _ in 1..self.line {
            offset += lines.next()?.len()
        }
        let line = lines.next()?.trim_end_matches(['\r', '\n']);
        let n = self.column.checked_sub(1)?;
        if n == line.chars().count() {
            return Some(offset + line.len());
        }
        Some(offset + line.char_indices().nth(n)?.0)
    }
}

/// 收据不记录命令、环境或原始 stdout。定位另需核实输入和收据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// 已送验的内容和环境，未送验的历史命令不能借用当前批次。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<crate::validation::Proof>,
    /// 测试层的实际数量，不从退出码推定。
    #[serde(default)]
    pub tests: Option<Counts>,
    /// 同批任务共用操作号。
    pub operation: Uuid,
    /// 图内唯一 ID。
    pub id: String,
    /// 建树收据。
    pub tree: Uuid,
    /// 启动前指纹。
    pub input: Fingerprint,
    /// 当次完整审批摘要。
    pub digest: Fingerprint,
    /// 退出后复核。
    pub state: State,
    /// 真实开始时间。
    pub started: SystemTime,
    /// 从开始至复核的耗时。
    pub millis: u64,
    /// 仅保留结构化定位。
    pub locations: Vec<Location>,
}

/// 已核对的仓和命令输入。
#[derive(Clone, Debug, Serialize)]
pub struct Root {
    /// 已送验且当前内容仍一致时才产生可采信的批次。
    pub proof: Option<crate::validation::Proof>,
    /// 受保护的检出不能接受交互输入。
    pub protected: bool,
    /// 没有远端规则时省去额外仓状态读取。
    pub has_pipelines: bool,
    /// 该仓依条件装配的进程声明。
    pub services: Vec<gitspace_domain::services::Spec>,
    /// 原检出绑定。
    pub binding: Binding,
    /// 实际工作目录。
    pub cwd: PathBuf,
    /// 代码、索引、策略与分支指纹。
    pub input: Fingerprint,
    /// 已完成安装时复用。
    pub ready: bool,
    /// 只有原建树计划能够执行安装。
    #[serde(skip)]
    pub install: Option<TreePlan>,
}

/// 重新解析磁盘主记录和当前有效差量。拒绝在受保护的暂存集合上运行可写脚本。
pub fn inspect(
    port: &impl ReviewPort,
    page: Arc<Page>,
    repo: &str,
) -> io::Result<(Root, BTreeMap<String, Job>)> {
    let (task, policy) = task_for(port, &page, repo)?;
    let row = &policy.repositories()[0];
    let jobs = jobs::assemble(repo, &row.proposed).map_err(invalid)?;
    let p = preview_tree(port, page.clone(), repo, false)?;
    let data = p.data();
    let tree = data.tree.clone().ok_or_else(|| invalid("尚未建树"))?;
    let ready = data.step == Step::Ready;
    if !ready && !matches!(data.step, Step::Install(_)) {
        return Err(invalid(format!("请先完成{}", data.step.label())));
    }
    if row.config != data.config
        || page
            .document
            .project
            .as_ref()
            .and_then(|p| p.delivery.as_ref())
            .and_then(|f| f.repos.get(repo))
            .is_some_and(|l| l.finish.is_some())
    {
        return Err(invalid("配置已变化或任务已经收尾"));
    }
    let h = port.history(&tree.checkout, None, 1)?;
    let protected = !port.book(&task)?.protected.is_empty()
        || h.status
            .changes
            .iter()
            .any(|c| c.side == gitspace_domain::history::Side::Index);
    let proof = if ready {
        crate::validation::capture(port, page.clone(), repo, &tree, &row.config, &row.proposed)?
    } else {
        None
    };
    if h.status.operation.is_some() || protected && proof.is_none() {
        return Err(invalid("存在 Git 操作或审阅保护，禁止回写型任务"));
    }
    let input = Fingerprint::of(&(
        &tree,
        &row.config,
        &h.oid,
        port.command_input(&tree)?,
        &proof,
    ))?;
    let cwd = data.root.join(&tree.checkout.relative_path);
    Ok((
        Root {
            proof,
            protected,
            has_pipelines: row
                .proposed
                .fields
                .keys()
                .any(|k| k.starts_with("pipeline.")),
            services: gitspace_domain::services::specs(repo, &row.proposed).map_err(invalid)?,
            binding: tree,
            cwd,
            input,
            ready,
            install: (!ready).then_some(p),
        },
        jobs,
    ))
}

/// 未准备仓的错误独立列出，不妨碍已准备且无依赖的节点。
#[derive(Clone, Debug)]
pub struct Board {
    /// 工作区主记录。
    pub page: Arc<Page>,
    /// 图按本区需求合并，依赖允许显式跨仓。
    pub graph: BTreeMap<String, Job>,
    /// 仓级输入。
    pub roots: BTreeMap<String, Root>,
    /// 暂不可用的仓及原因。
    pub issues: BTreeMap<String, String>,
    /// 此工作区正在人工验收。
    pub manual: bool,
}
impl Board {
    /// 从本轮已确认的分工逐仓求值。
    pub fn load(port: &impl ReviewPort, page: Arc<Page>, manual: bool) -> io::Result<Self> {
        let project = page
            .document
            .project
            .as_ref()
            .filter(|p| p.workflow == Workflow::Development)
            .ok_or_else(|| invalid("请选择研发需求"))?;
        let mut graph = BTreeMap::new();
        let mut roots = BTreeMap::new();
        let mut issues = BTreeMap::new();
        for a in &project.repositories {
            match inspect(port, page.clone(), &a.repo) {
                Ok((root, jobs)) => {
                    graph.extend(jobs);
                    roots.insert(a.repo.clone(), root);
                }
                Err(e) => {
                    issues.insert(a.repo.clone(), e.to_string());
                }
            }
        }
        Ok(Self {
            page,
            graph,
            roots,
            issues,
            manual,
        })
    }

    /// 用户可核对单一目标及其依赖闭包，或显式选择全部。
    pub fn plan(&self, targets: BTreeSet<String>) -> io::Result<Plan> {
        let order = jobs::order(&self.graph, &targets).map_err(invalid)?;
        if order.is_empty() {
            return Err(invalid("尚无可执行任务"));
        }
        let digest = Fingerprint::of(&(
            &self.page.version,
            &self.graph,
            &self.roots,
            &order,
            self.manual,
        ))?;
        Ok(Plan {
            reuse: BTreeMap::new(),
            board: self.clone(),
            order,
            digest,
            operation: Uuid::new_v4(),
            created: SystemTime::now(),
        })
    }
}

/// 单次批准只对展示过的节点及当时输入有效。
#[derive(Clone, Debug)]
pub struct Plan {
    reuse: BTreeMap<String, Record>,
    board: Board,
    order: Vec<String>,
    digest: Fingerprint,
    operation: Uuid,
    created: SystemTime,
}
impl Plan {
    /// 同一依赖闭包重试时，复用输入与前置均未改变的成功节点。无失败记录时按新一轮运行。
    pub fn retry(mut self, previous: &BTreeMap<String, Record>) -> Self {
        if self.order.iter().any(|k| {
            previous.get(k).is_some_and(|r| {
                r.digest == self.digest && matches!(r.state, State::Failed(_) | State::Cancelled)
            })
        }) {
            for id in &self.order {
                let job = &self.board.graph[id];
                if let Some(r) = previous.get(id)
                    && r.digest == self.digest
                    && r.id == *id
                    && r.state == State::Passed
                    && r.input == self.board.roots[&job.repo].input
                    && job.needs.iter().all(|n| {
                        self.reuse.contains_key(n)
                            || self.board.graph.get(n).is_some_and(|j| {
                                j.kind == Kind::Install && self.board.roots[&j.repo].ready
                            })
                    })
                {
                    self.reuse.insert(id.clone(), r.clone());
                }
            }
        }
        self
    }
    /// 复用收据逐项核对，无法确认时中断，不能擅自扩展执行范围。
    pub fn reuse(&self) -> &BTreeMap<String, Record> {
        &self.reuse
    }
    /// 审批对象不可变。
    pub fn board(&self) -> &Board {
        &self.board
    }
    /// 展示执行顺序。
    pub fn order(&self) -> &[String] {
        &self.order
    }
    /// 去重键。
    pub fn operation(&self) -> Uuid {
        self.operation
    }
    /// 预览摘要。
    pub fn digest(&self) -> &Fingerprint {
        &self.digest
    }

    /// 执行前对比整份方案。等待用户期间不持锁。
    pub fn recheck(&self, port: &impl ReviewPort, manual: bool) -> io::Result<()> {
        if !self.created.elapsed().is_ok_and(|v| v.as_secs() < 300) {
            return Err(invalid("运行计划已过期"));
        }
        let now = Board::load(port, self.board.page.clone(), manual)?
            .plan(self.order.iter().cloned().collect())?;
        if self.digest != now.digest {
            return Err(invalid("输入、任务图或验收保护已变化"));
        }
        Ok(())
    }
    /// 图内只串行执行已批准节点，依赖状态逐项重新计算。
    pub fn schedule(
        &self,
        mut run: impl FnMut(&str, &Job, &Root) -> io::Result<State>,
    ) -> io::Result<BTreeMap<String, State>> {
        let mut states = BTreeMap::new();
        for id in &self.order {
            let job = &self.board.graph[id];
            let root = &self.board.roots[&job.repo];
            let mut state = jobs::gate(job, &states, self.board.manual);
            if job.kind == Kind::Install && root.ready || self.reuse.contains_key(id) {
                state = State::Reused
            }
            if state == State::Planned {
                state = run(id, job, root)?
            }
            states.insert(id.clone(), state);
        }
        Ok(states)
    }
}

/// 执行结果按图节点分开，未授权、依赖失败和命令退出不可混用。
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// 按本次目标收集。
    pub states: BTreeMap<String, State>,
    /// 最近执行收据。
    pub records: BTreeMap<String, Record>,
    /// 仅驻留当前视图。
    pub output: BTreeMap<String, Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 同一文件中按 UTF-8 字符求字节选区，越界或越仓一律不跳转。
    #[test]
    fn diagnostics_are_relative_and_checked() {
        let text = "首\n甲乙\n";
        let l = Location::parse(" --> src/demo.rs:2:2");
        assert_eq!(
            l.as_ref().and_then(|s| s.offset(text)),
            Some("首\n甲".len())
        );
        assert_eq!(
            Location::parse("src/a:5:1").and_then(|s| s.offset(text)),
            None
        );
        for s in [
            "../file:1:2",
            "/a:2:3",
            "a/.git/head:1:1",
            "src/token:3:2",
            "a:0:1",
            "https://a/x:1:3",
        ] {
            assert_eq!(Location::parse(s), None);
        }
    }
}

/// 受信任务的单一汇总协议。相互矛盾的汇总、缺字段和溢出都按未解析处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Counts {
    /// 实际通过。
    pub passed: u32,
    /// 实际失败。
    pub failed: u32,
    /// 明确跳过。
    pub skipped: u32,
}
impl Counts {
    /// 只采纳显式机器行。禁止从首尾零散的测试日志估计通过率。
    pub fn parse(lines: &[String]) -> Option<Self> {
        let mut summaries = lines
            .iter()
            .filter_map(|s| s.strip_prefix("gitspace-test "));
        let result = serde_json::from_str(summaries.next()?).ok()?;
        summaries.next().is_none().then_some(result)
    }
    /// 分母不含跳过项。
    pub fn label(self) -> String {
        let total = u64::from(self.passed) + u64::from(self.failed);
        let ratio = if total == 0 {
            "无已执行用例".into()
        } else {
            format!("{:.1}%", f64::from(self.passed) * 100. / total as f64)
        };
        format!(
            "通过 {} · 失败 {} · 跳过 {} · {ratio}",
            self.passed, self.failed, self.skipped
        )
    }
}

#[cfg(test)]
mod count_tests {
    use super::*;
    /// 重复、未解析与零执行都不能获得测试通过状态。
    #[test]
    fn parse_one_machine_summary() {
        let msg = r#"gitspace-test {"passed":1,"failed":1,"skipped":4}"#.to_owned();
        let result = Counts::parse(std::slice::from_ref(&msg));
        assert!(result.is_some_and(|c| c.label().contains("50.0%")));
        assert!(Counts::parse(&[msg.clone(), msg]).is_none());
        assert!(Counts::parse(&["ok".into()]).is_none());
        assert!(
            Counts {
                passed: 0,
                failed: 0,
                skipped: 4
            }
            .label()
            .contains("无已执行用例")
        );
    }
}
