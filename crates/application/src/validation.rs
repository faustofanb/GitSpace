//! 送验依据和实时收据交集。任务、人工验收、远端结果和上轮测试保持独立。
use crate::{
    documents::Page,
    invalid, jobs,
    policy::Fingerprint,
    remote,
    review::{self, ReviewPort},
};
use gitspace_domain::{
    delivery::{Ledger, ResultKind, Rules},
    history::Oid,
    jobs::{self as graph, Kind, State},
    policy::Effective,
    remote::{Adapter, Stage},
    trees::Binding,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::PathBuf, sync::Arc};
use uuid::Uuid;

/// 命令开始和结束都必须是同一批次。提交后仅允许索引语义与审阅仍一致的版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    /// 原批次。
    pub attempt: Uuid,
    /// 需求正文、配置、绑定和规范索引。
    pub input: String,
    /// 运行前实际 HEAD，保留追溯。
    pub head: Oid,
    /// 仅记录环境代号，无连接信息。
    pub environment: String,
}

/// 沿用已有语义指纹。送验入口已拒绝未暂存、未审阅、未跟踪和冲突文件。
pub fn fingerprint(
    page: &Page,
    tree: &Binding,
    config: &Fingerprint,
    index: &Fingerprint,
) -> io::Result<String> {
    Ok(Fingerprint::of(&(tree, config, index, &page.document.title, page.body()))?.0)
}

/// 未送验时允许运维独立显示结果，但不能把先前运行移作本轮验收证据。
pub fn capture(
    port: &impl ReviewPort,
    page: Arc<Page>,
    repo: &str,
    tree: &Binding,
    config: &Fingerprint,
    policy: &Effective,
) -> io::Result<Option<Proof>> {
    let Some(ledger) = page
        .document
        .project
        .as_ref()
        .and_then(|p| p.delivery.as_ref())
        .and_then(|flow| flow.repos.get(repo))
    else {
        return Ok(None);
    };
    let Some(attempt) = ledger.attempt else {
        return Ok(None);
    };
    if page.document.state.as_deref() != Some("review") || ledger.finish.is_some() {
        return Ok(None);
    }
    let current = review::open(port, page.clone(), repo, None, None)?;
    if current.tree != *tree
        || !current.blockers().is_empty()
        || current.facts.stamp.policy != *config
    {
        return Ok(None);
    }
    let input = fingerprint(&page, tree, config, &port.semantic_index(tree)?)?;
    Ok((input == ledger.input).then(|| Proof {
        attempt,
        input,
        head: current.facts.stamp.head,
        environment: Rules::resolve(policy).environment,
    }))
}

/// 只读证据来自同一现存登记，不在交付入口调用脚本或远端。
pub trait Results: ReviewPort {
    /// 最后一次本地运行。
    fn job(&self, tree: &Binding, id: &str) -> io::Result<Option<jobs::Record>>;
    /// 最后一次远端核对。
    fn pipeline(&self, tree: &Binding, id: &str) -> io::Result<Option<remote::Record>>;
    /// 从原有基线与保留分支定位测试路径，原提交消失时显式保留缺口。
    fn test_paths(
        &self,
        tree: &Binding,
        base: &Oid,
        tip: &Oid,
        tests: &[Oid],
    ) -> io::Result<Vec<PathBuf>>;
}

/// 上轮测试不自动获得本轮通过资格。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suite {
    /// 原轮次。
    pub round: u64,
    /// 测试来源。
    pub tests: Vec<Oid>,
    /// 当前仍可达的来源。
    pub carried: Vec<Oid>,
    /// 原测试路径，仅供人工核实覆盖。
    pub paths: Vec<PathBuf>,
    /// 无法取得路径时展示原因。
    pub issue: Option<String>,
}

/// 按配置中的节点名和最新运行号显示，未形成收据时也有行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// 完整描述，含标识和分层结果。
    pub description: String,
    /// 当前可参与必要条件判断。
    pub passed: bool,
    /// 由本地实际执行确认，远端结果不能代替本地验证。
    pub execution: Option<(Uuid, ResultKind)>,
}

/// 逐仓运行与验收关联。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Validation {
    /// 当前可核对的实际结果。
    pub checks: BTreeMap<String, Check>,
    /// 同仓早期轮次的测试线。
    pub history: Vec<Suite>,
}
impl Validation {
    /// 远端只在清理结案时作为额外条件，不能因尚未提交而卡住本地验证。
    pub fn missing(&self, rules: &Rules, remote: bool) -> Vec<String> {
        rules
            .required
            .iter()
            .filter(|k| {
                k.starts_with("job.") != remote && !self.checks.get(*k).is_some_and(|c| c.passed)
            })
            .cloned()
            .collect()
    }
    /// 旧工具证据在新一次失败、版本漂移后失效。人工录入与工具采纳分别追溯。
    pub fn accepted(&self, ledger: &Ledger, rules: &Rules) -> bool {
        if !self.missing(rules, false).is_empty() {
            return false;
        }
        let mut effective = ledger.clone();
        for e in &mut effective.evidence {
            if let Some((key, id)) = &e.execution
                && !self
                    .checks
                    .get(key)
                    .is_some_and(|c| c.passed && c.execution == Some((*id, e.kind)))
            {
                e.kind = ResultKind::Tests(0);
            }
        }
        effective.passed(rules)
    }

    /// 仅将当前批次可验证的测试或编译交给人工确认。测试数取自原收据。
    pub fn import(&self, key: &str, id: Uuid) -> io::Result<(ResultKind, String)> {
        let c = self
            .checks
            .get(key)
            .filter(|c| c.passed)
            .ok_or_else(|| invalid("该任务尚无本轮可采用的收据"))?;
        let (_, kind) = c
            .execution
            .filter(|(operation, _)| *operation == id)
            .ok_or_else(|| invalid("执行号已变化"))?;
        Ok((kind, format!("{key} · {}", c.description)))
    }
}

/// 输入、批次以及树收据都应匹配，不以同名脚本或旧轮次补缺。
fn local(record: &jobs::Record, kind: Kind, ledger: &Ledger, environment: &str) -> Check {
    let exact = record.proof.as_ref().is_some_and(|p| {
        Some(p.attempt) == ledger.attempt && p.input == ledger.input && p.environment == environment
    });
    let ok = record.state == State::Passed && exact;
    let tests = record.tests.filter(|n| n.failed == 0 && n.passed > 0);
    let passed = ok && (kind != Kind::Test || tests.is_some());
    let result = match kind {
        Kind::Test => tests.map(|n| ResultKind::Tests(n.passed)),
        Kind::Compile => Some(ResultKind::Built),
        _ => None,
    };
    let state = if exact {
        "本批次"
    } else {
        "未送验或已过期"
    };
    Check {
        description: format!(
            "{state} · {} · {} · {} · {}",
            record.operation,
            record.state.label(),
            record.tests.map(|n| n.label()).unwrap_or_default(),
            record
                .proof
                .as_ref()
                .map(|p| p.head.as_str())
                .unwrap_or_default()
        ),
        passed,
        execution: result.filter(|_| passed).map(|k| (record.operation, k)),
    }
}

/// 拆开远端各层，环境不符只使对应的部署和健康证据失效。
fn stages(
    out: &mut Validation,
    adapter: &Adapter,
    record: Option<&remote::Record>,
    current: bool,
    environment: &str,
) {
    let value = record.and_then(|r| r.result.as_ref());
    for (name, stage) in [
        ("pipeline", value.map(|r| r.pipeline)),
        ("artifact", value.map(|r| r.artifact)),
        ("deployment", value.map(|r| r.deployment)),
        ("health", value.map(|r| r.health)),
    ] {
        let env = value.and_then(|r| r.environment.as_deref());
        let scoped = current
            && (!matches!(name, "deployment" | "health")
                || environment.is_empty()
                || env == Some(environment));
        let label = if value.is_none() {
            "未核实"
        } else if scoped {
            "当前"
        } else {
            "历史或环境不符"
        };
        let stage = stage.unwrap_or_default();
        out.checks.insert(
            format!("{name}.{}", adapter.id),
            Check {
                passed: scoped && stage == Stage::Passed,
                execution: None,
                description: format!(
                    "{label} · {} · 运行 {} · 环境 {}",
                    stage.label(),
                    value.map(|r| r.run.as_str()).unwrap_or("未知"),
                    env.unwrap_or("未知")
                ),
            },
        );
    }
}

/// 交付复核期间只读取已存在的运行收据，适配器不能隐式连接远端或启动进程。
pub fn inspect(
    port: &impl Results,
    page: &Page,
    row: &crate::delivery::Row,
    policy: &Effective,
) -> io::Result<Validation> {
    let repo = row
        .task
        .primary
        .relative_path
        .to_str()
        .ok_or_else(|| invalid("无法识别分工仓"))?;
    let mut out = Validation::default();
    for (id, job) in graph::assemble(repo, policy).map_err(invalid)? {
        if job.kind == Kind::Install {
            continue;
        }
        let name = id
            .strip_prefix(&format!("{repo}::"))
            .ok_or_else(|| invalid("任务不在本仓"))?;
        let check = match port.job(&row.tree, &id)? {
            Some(record) => local(&record, job.kind, &row.ledger, &row.rules.environment),
            None => Check {
                passed: false,
                execution: None,
                description: "未运行".into(),
            },
        };
        out.checks.insert(format!("job.{name}"), check);
    }
    for adapter in Adapter::list(policy).map_err(invalid)? {
        let prior = port.pipeline(&row.tree, &adapter.id)?;
        let matches = prior
            .as_ref()
            .is_some_and(|r| r.current(&row.tree, &adapter, &row.actual.head))
            && row
                .changes
                .iter()
                .all(|c| matches!(c.side, gitspace_domain::history::Side::Commit { .. }));
        stages(
            &mut out,
            &adapter,
            prior.as_ref(),
            matches,
            &row.rules.environment,
        );
    }
    for frozen in page.document.project.iter().flat_map(|p| &p.history) {
        let Some(origin) = frozen.origins.get(repo) else {
            continue;
        };
        if origin.tests.is_empty() {
            continue;
        }
        let mut suite = Suite {
            round: frozen.round,
            tests: origin.tests.clone(),
            carried: vec![],
            paths: vec![],
            issue: None,
        };
        match port.test_paths(&row.tree, &origin.base, &origin.tip, &origin.tests) {
            Ok(paths) => suite.paths = paths,
            Err(e) => suite.issue = Some(e.to_string()),
        }
        for test in &origin.tests {
            match port.ancestor(&row.task.primary, test, &row.actual.head) {
                Ok(true) => suite.carried.push(test.clone()),
                Ok(false) => {}
                Err(e) => suite.issue = Some(e.to_string()),
            }
        }
        out.history.push(suite);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::{
        delivery::Evidence,
        remote::{Action, Request, ResultSet},
    };
    use std::time::SystemTime;

    /// 仅合成收据，不启动构建工具。
    fn receipt() -> io::Result<(Ledger, jobs::Record)> {
        let id = Uuid::new_v4();
        let input = "confirmed".to_owned();
        let ledger = Ledger {
            attempt: Some(id),
            input: input.clone(),
            ..Ledger::default()
        };
        let head = Oid::parse(&"1".repeat(40)).ok_or_else(|| invalid("fixture"))?;
        let proof = Proof {
            attempt: id,
            input,
            head,
            environment: "qa".into(),
        };
        let record = jobs::Record {
            proof: Some(proof),
            operation: Uuid::new_v4(),
            id: "repo::unit".into(),
            tree: Uuid::new_v4(),
            input: Fingerprint::bytes(b"content"),
            digest: Fingerprint::bytes(b"selection"),
            state: State::Passed,
            started: SystemTime::UNIX_EPOCH,
            millis: 5,
            tests: Some(jobs::Counts {
                passed: 4,
                failed: 0,
                skipped: 1,
            }),
            locations: vec![],
        };
        Ok((ledger, record))
    }
    /// 批次、环境与输入版本缺一不可。编译不能扮作通过测试。
    #[test]
    fn acceptance_is_bound_to_attempt_content_and_environment() -> io::Result<()> {
        let (mut l, mut r) = receipt()?;
        assert!(local(&r, Kind::Test, &l, "qa").passed);
        assert!(!local(&r, Kind::Test, &l, "different").passed);
        assert_eq!(
            local(&r, Kind::Compile, &l, "qa").execution,
            Some((r.operation, ResultKind::Built))
        );
        l.input = "changed".into();
        assert!(!local(&r, Kind::Test, &l, "qa").passed);
        l.input = "confirmed".into();
        l.attempt = Some(Uuid::new_v4());
        assert!(!local(&r, Kind::Test, &l, "qa").passed);
        r.proof = None;
        assert!(!local(&r, Kind::Test, &l, "qa").passed);
        Ok(())
    }

    /// 新执行失败或结果更换后，不能继续把先前的收据算作通过。
    #[test]
    fn adoption_needs_the_current_operation() -> io::Result<()> {
        let (mut ledger, mut r) = receipt()?;
        let key = "job.unit".to_string();
        let mut set = Validation::default();
        let rules = Rules {
            validation: "tests".into(),
            ..Rules::default()
        };
        set.checks
            .insert(key.clone(), local(&r, Kind::Test, &ledger, "qa"));
        assert!(!set.accepted(&ledger, &rules));
        let (kind, detail) = set.import(&key, r.operation)?;
        ledger.evidence.push(Evidence {
            kind,
            detail,
            execution: Some((key.clone(), r.operation)),
            attempt: ledger.attempt.ok_or_else(|| invalid("fixture"))?,
            input: ledger.input.clone(),
        });
        assert!(set.accepted(&ledger, &rules));
        let old = r.operation;
        r.operation = Uuid::new_v4();
        set.checks
            .insert(key.clone(), local(&r, Kind::Test, &ledger, "qa"));
        assert!(!set.accepted(&ledger, &rules));
        assert!(set.import(&key, old).is_err());
        r.tests = Some(jobs::Counts {
            passed: 0,
            failed: 0,
            skipped: 4,
        });
        set.checks
            .insert(key.clone(), local(&r, Kind::Test, &ledger, "qa"));
        assert!(set.import(&key, r.operation).is_err());
        Ok(())
    }

    /// 结案需要的部署与健康独立于本地验收和流水线；实际版本或环境变化后重新待核。
    #[test]
    fn remote_layers_do_not_imply_each_other() -> io::Result<()> {
        let (ledger, r) = receipt()?;
        let proof = r.proof.ok_or_else(|| invalid("fixture"))?;
        let adapter = Adapter {
            id: "cd".into(),
            program: "adapter".into(),
            project: "example".into(),
            flow: "check".into(),
            readable: true,
            trigger: false,
            trace: vec![],
        };
        let result = ResultSet {
            request: r.operation,
            version: 1,
            flow: adapter.flow.clone(),
            project: adapter.project.clone(),
            branch: "topic".into(),
            commit: proof.head.clone(),
            run: "r4".into(),
            pipeline: Stage::Passed,
            artifact: Stage::Passed,
            deployment: Stage::Passed,
            environment: Some("qa".into()),
            health: Stage::Unknown,
        };
        let input = Request {
            version: 1,
            action: Action::Status,
            request: r.operation,
            flow: adapter.flow.clone(),
            project: adapter.project.clone(),
            branch: "topic".into(),
            commit: proof.head,
            run: Some("r4".into()),
        };
        let record = remote::Record {
            tree: r.tree,
            operation: r.operation,
            adapter: Fingerprint::of(&adapter)?,
            input,
            result: Some(result),
            pending: false,
            issue: None,
            at: r.started,
        };
        let mut set = Validation::default();
        let rules = Rules {
            required: vec![
                "job.unit".into(),
                "pipeline.cd".into(),
                "deployment.cd".into(),
                "health.cd".into(),
            ],
            ..Rules::default()
        };
        stages(&mut set, &adapter, Some(&record), true, "qa");
        assert_eq!(set.missing(&rules, true), ["health.cd"]);
        assert_eq!(set.missing(&rules, false), ["job.unit"]);
        assert!(!set.accepted(&ledger, &rules));
        stages(&mut set, &adapter, Some(&record), true, "other");
        assert_eq!(set.missing(&rules, true), ["deployment.cd", "health.cd"]);
        stages(&mut set, &adapter, Some(&record), false, "qa");
        assert_eq!(set.missing(&rules, true).len(), 3);
        Ok(())
    }
}
