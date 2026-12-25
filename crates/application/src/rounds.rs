//! 同一 ID 的新轮必须在每个仓准备完成后一次发布。关系不触发对端的业务流转。
use crate::{
    documents::{DocumentStore, Library, Page, SaveError, WritePlan},
    invalid,
    policy::{Fingerprint, PolicyStore, Source},
    trees::{Step, TreePort, preview_reopen},
    work::{self, Action, Decision},
};
use gitspace_domain::{
    CheckoutIdentity,
    delivery::Track,
    documents::{Frozen, Kind, Origin, Relation},
    history::History,
    trees::{Binding, local},
};
use std::{
    collections::BTreeMap,
    io,
    sync::Arc,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// 比较上轮保留点、原始基线和本轮候选，不能把同名替换的分支解释为旧分支。
pub(crate) fn verify_origin(
    port: &impl TreePort,
    page: &Page,
    repo: &str,
    old: &Binding,
    history: &History,
    base: Option<&gitspace_domain::trees::Baseline>,
    configured: bool,
) -> io::Result<Origin> {
    let ledger = page
        .document
        .project
        .as_ref()
        .and_then(|p| p.delivery.as_ref())
        .and_then(|d| d.repos.get(repo))
        .ok_or_else(|| invalid("缺少已核实的上轮结果"))?;
    let finish = ledger
        .finish
        .as_ref()
        .filter(|f| f.receipt == old.receipt && f.branch == old.branch)
        .ok_or_else(|| invalid("保留点和原绑定不符，完成轮次未改变"))?;
    let tests = ledger
        .sources
        .iter()
        .filter(|s| s.track == Track::Tests)
        .map(|s| s.oid.clone())
        .collect::<Vec<_>>();
    if local(history, &finish.branch).ok().as_ref() != Some(&finish.head)
        || !port.ancestor(&history.checkout, &old.base, &finish.head)?
    {
        return Err(invalid(format!(
            "保留分支 {} 缺失、移动或基线不符。原终点 {}，{} 笔测试来源尚不能恢复。原轮仍完成。",
            finish.branch,
            finish.head.as_str(),
            tests.len()
        )));
    }
    let next = if configured {
        base.ok_or_else(|| invalid("当前模板或上游起点不可用，请核对角色"))?
            .oid
            .clone()
    } else {
        finish.head.clone()
    };
    let mut origin = Origin {
        base: old.base.clone(),
        branch: finish.branch.clone(),
        tip: finish.head.clone(),
        tests,
        next,
        carried: vec![],
    };
    check_tests(port, &history.checkout, &mut origin)?;
    Ok(origin)
}

/// 可达表示能从该节点追溯，不推断测试仍有效或已执行。
pub(crate) fn check_tests(
    port: &impl TreePort,
    primary: &CheckoutIdentity,
    origin: &mut Origin,
) -> io::Result<()> {
    origin.carried.clear();
    for oid in &origin.tests {
        if !port.ancestor(primary, oid, &origin.tip)? {
            return Err(invalid("原测试来源不可达，不能用同名分支替代"));
        }
        if port.ancestor(primary, oid, &origin.next)? {
            origin.carried.push(oid.clone())
        }
    }
    Ok(())
}

/// 已核对所有分工仓的最终重开计划，准备阶段只留下独立的单步收据。
#[derive(Clone, Debug)]
pub struct Reopen {
    page: Arc<Page>,
    old: Frozen,
    registration: Uuid,
    policy: Option<Uuid>,
    digest: Fingerprint,
    operation: Uuid,
    created: SystemTime,
}

/// 每次都从上轮完成原文、当前登记与每个实际任务树计算。
pub fn prepare(port: &impl TreePort, page: Arc<Page>) -> io::Result<Reopen> {
    let d = &page.document;
    let project = d.project.as_ref().ok_or_else(|| invalid("未立项"))?;
    let mut origins = BTreeMap::new();
    let mut evidence = vec![];
    for repo in &project.repositories {
        let plan = preview_reopen(port, page.clone(), &repo.repo, false)?;
        let data = plan.data();
        if data.step != Step::Ready || data.tree.is_none() {
            return Err(invalid(format!(
                "{} 仍需{}，原轮保持完成",
                repo.repo,
                data.step.label()
            )));
        }
        origins.insert(
            repo.repo.clone(),
            data.origin.clone().ok_or_else(|| invalid("上轮来源缺失"))?,
        );
        evidence.push(plan.digest().clone())
    }
    if origins.is_empty() {
        return Err(invalid("缺少新轮分工仓"));
    }
    let old = Frozen {
        round: d.round.ok_or_else(|| invalid("轮次缺失"))?,
        operation: project.decision(),
        version: page.version.0.clone(),
        origins,
    };
    let registration = port.catalog().find(d.key.workspace)?.version;
    let policy = port
        .policies()
        .inputs(d.key.workspace, Source::Active)?
        .version;
    let digest = Fingerprint::of(&(&old, &evidence, registration, policy))?;
    Ok(Reopen {
        page,
        old,
        registration,
        policy,
        digest,
        operation: Uuid::new_v4(),
        created: SystemTime::now(),
    })
}

impl Reopen {
    /// 只读确认窗口。
    pub fn prior(&self) -> &Frozen {
        &self.old
    }
    /// 供持锁适配器核对同一页。
    pub fn page(&self) -> &Arc<Page> {
        &self.page
    }
    /// 在登记锁内重新核验后才构造下一轮原文。任何准备失败都不更新已完成主记录。
    pub fn recheck(
        &self,
        port: &impl TreePort,
        store: &impl DocumentStore,
    ) -> io::Result<WritePlan> {
        if self.created.elapsed().map_err(io::Error::other)? > Duration::from_secs(300)
            || prepare(port, self.page.clone())?.digest != self.digest
        {
            return Err(invalid("重开审批已过期、分支或仓配置已变化"));
        }
        let page = &self.page;
        let work = page
            .document
            .project
            .as_ref()
            .ok_or_else(|| invalid("主记录缺失"))?;
        let raw = work
            .reopen(&page.raw, store.layout(), self.old.clone(), self.operation)
            .map_err(invalid)?;
        let after = Arc::new(
            Page::parse(
                store.workspace(),
                store.layout(),
                page.path.clone(),
                raw.into(),
            )
            .map_err(invalid)?,
        );
        let decision = Decision {
            schema_version: 1,
            operation: self.operation,
            workspace: store.workspace(),
            registration: self.registration,
            policy: self.policy,
            action: Action::Advance,
            plan: self.digest.clone(),
            before: Some(page.version.clone()),
            after: after.version.clone(),
            scope: work::scope(&after)?,
            approval: None,
            at: self.created,
        };
        Ok(WritePlan {
            before: Some(page.clone()),
            after,
            decision: Some(decision),
        })
    }
}

/// 上下文必须来自当前本区库。业务关系仅写一端，由原有集合校验处理环与失效目标。
pub fn relate(
    store: &impl DocumentStore,
    library: &Library,
    page: Arc<Page>,
    target: &Page,
    kind: Relation,
) -> Result<Arc<Page>, SaveError> {
    let from = &page.document.key;
    let to = &target.document.key;
    if library.workspace != store.workspace()
        || from.workspace != to.workspace
        || page.document.kind != Kind::Requirement
        || target.document.kind != Kind::Requirement
        || !library
            .find(from)
            .is_some_and(|v| v.version == page.version)
        || !library
            .find(to)
            .is_some_and(|v| v.version == target.version)
        || library.edges.iter().any(|e| {
            e.kind == kind
                && ((e.from == from.id && e.to == to.id)
                    || (kind == Relation::Related && e.from == to.id && e.to == from.id))
        })
    {
        return Err(invalid("关系已存在、版本已变或目标不在本区需求集合").into());
    }
    let raw = page
        .document
        .relate(&page.raw, store.layout(), to, kind, &target.wiki())
        .map_err(invalid)?;
    let after = Arc::new(
        Page::parse(
            store.workspace(),
            store.layout(),
            page.path.clone(),
            raw.into(),
        )
        .map_err(invalid)?,
    );
    store.publish_document(WritePlan {
        before: Some(page),
        after: after.clone(),
        decision: None,
    })?;
    Ok(after)
}
