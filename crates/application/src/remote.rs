//! 远端请求与对账状态。无供应商运行 ID 时只能按原请求查询，不自动重发触发请求。
use crate::{
    documents::Page,
    invalid,
    policy::Fingerprint,
    trees::{TreePort, task_for},
};
use gitspace_domain::{
    Head,
    history::Oid,
    remote::{Action, Adapter, Request, ResultSet},
    trees::Binding,
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, sync::Arc, time::SystemTime};
use uuid::Uuid;

/// 单树单规则最近一次交互，持久化不复制凭据、原始输出或 stderr。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// 用于磁盘 CAS。
    pub operation: Uuid,
    /// 建树收据。
    pub tree: Uuid,
    /// 适配器目标摘要。
    pub adapter: Fingerprint,
    /// 原始请求，可能正在对账。
    pub input: Request,
    /// 已核实的当前结果。
    pub result: Option<ResultSet>,
    /// 有触发结果尚未确认。
    pub pending: bool,
    /// 此次结果是否缺失。
    pub issue: Option<String>,
    /// 上一次尝试时间。
    pub at: SystemTime,
}
impl Record {
    /// 失败或响应不匹配时只接受可验证的 ID，不能以异常退出前的输出宣告成功。
    pub fn observe(&mut self, reply: Option<ResultSet>, exited: bool) {
        let value = reply.filter(|v| v.matches(&self.input));
        if let Some(v) = &value {
            self.input.run = Some(v.run.clone())
        }
        if exited && let Some(v) = value {
            self.pending = !v.pipeline.terminal();
            self.result = Some(v);
            self.issue = None;
            return;
        }
        self.result = None;
        self.issue = Some(
            if exited {
                "无有效运行号或版本不匹配"
            } else {
                "通信中断、非零退出或超时，须对账"
            }
            .into(),
        );
    }

    /// 旧输入只可显示为历史，不参与当前审批。
    pub fn current(&self, tree: &Binding, adapter: &Adapter, commit: &Oid) -> bool {
        self.tree == tree.receipt
            && self.input.commit == *commit
            && self.input.branch == tree.branch
            && Fingerprint::of(adapter).is_ok_and(|v| v == self.adapter)
            && self.result.as_ref().is_some_and(|v| v.matches(&self.input))
    }
}

/// 当前仓的实际分支、参数和最后一次运行。
#[derive(Clone, Debug)]
pub struct Row {
    /// 当前主记录。
    pub page: Arc<Page>,
    /// 原分工。
    pub repo: String,
    /// 受管检出。
    pub tree: Binding,
    /// 当次 HEAD。
    pub commit: Oid,
    /// 受管 cwd。
    pub cwd: PathBuf,
    /// 远端提供方。
    pub adapter: Adapter,
    /// 最近核对收据。
    pub prior: Option<Record>,
    /// 有本地修改时只提供已提交版本的查询。
    pub dirty: bool,
}

/// 查询独立于本地可写命令。只读状态允许审阅保护，但不能用工作文件模拟远端提交。
pub fn rows(port: &impl TreePort, page: Arc<Page>, repo: &str) -> io::Result<Vec<Row>> {
    let (task, policy) = task_for(port, &page, repo)?;
    let list = Adapter::list(&policy.repositories()[0].proposed).map_err(invalid)?;
    if list.is_empty() {
        return Ok(vec![]);
    }
    let journal = port.journal(&task.primary)?;
    let tree = journal
        .task(&task)?
        .ok_or_else(|| invalid("远端状态缺少受管检出"))?;
    let h = port.history(&tree.checkout, None, 1)?;
    if h.head != Head::Branch(tree.branch.clone()) {
        return Err(invalid("流水线原分支已改变"));
    }
    let commit = h.oid.ok_or_else(|| invalid("当前树尚无提交"))?;
    let cwd = port
        .catalog()
        .find(task.key.workspace)?
        .root
        .path
        .join(&tree.checkout.relative_path);
    Ok(list
        .into_iter()
        .map(|adapter| Row {
            repo: repo.into(),
            tree: tree.clone(),
            commit: commit.clone(),
            cwd: cwd.clone(),
            page: page.clone(),
            adapter,
            prior: None,
            dirty: !h.status.changes.is_empty() || h.status.operation.is_some(),
        })
        .collect())
}

/// 单次计划只面向一条流水线。
#[derive(Debug, Clone)]
pub struct Plan {
    row: Row,
    next: Record,
    before: Fingerprint,
    created: SystemTime,
}
impl Row {
    /// 状态加载不自动连接。访问同一执行时保留原请求号和运行号。
    pub fn plan(&self, action: Action, manual: bool) -> io::Result<Plan> {
        if !self.adapter.readable
            || action == Action::Trigger && (!self.adapter.trigger || manual || self.dirty)
        {
            return Err(invalid("流水线权限、人工保护或检出状态不允许该操作"));
        }
        let now = SystemTime::now();
        let next = prepare(self, action, now)?;
        let before = self.stamp()?;
        Ok(Plan {
            row: self.clone(),
            next,
            before,
            created: now,
        })
    }

    /// 完整审批对象，含上次收据，其他窗口重新查询后旧计划失效。
    fn stamp(&self) -> io::Result<Fingerprint> {
        Fingerprint::of(&(
            &self.page.version,
            &self.tree,
            &self.commit,
            &self.adapter,
            &self.prior,
            self.dirty,
            &self.cwd,
        ))
    }
}

/// 超时或仍在执行时保留原目标。查询对账不能悄悄切换提供方。
fn prepare(row: &Row, action: Action, now: SystemTime) -> io::Result<Record> {
    let adapter = Fingerprint::of(&row.adapter)?;
    let mut input = Request {
        version: 1,
        action,
        request: Uuid::new_v4(),
        project: row.adapter.project.clone(),
        flow: row.adapter.flow.clone(),
        branch: row.tree.branch.clone(),
        commit: row.commit.clone(),
        run: None,
    };
    let mut pending = action == Action::Trigger;
    if let Some(r) = &row.prior {
        if r.pending
            && (action == Action::Trigger || r.adapter != adapter || r.tree != row.tree.receipt)
        {
            return Err(invalid("前次触发待核对，只能按原提供方查询"));
        }
        if action == Action::Status
            && (r.pending
                || r.tree == row.tree.receipt
                    && r.adapter == adapter
                    && input.commit == r.input.commit)
        {
            if r.at.elapsed().is_ok_and(|elapsed| elapsed.as_secs() < 3) {
                return Err(invalid("两次远端查询至少间隔三秒"));
            }
            input = r.input.clone();
            input.action = Action::Status;
            pending = r.pending;
        }
    }
    Ok(Record {
        operation: Uuid::new_v4(),
        tree: row.tree.receipt,
        adapter,
        input,
        result: None,
        pending,
        issue: Some("请求已登记，结果待核对".into()),
        at: now,
    })
}
impl Plan {
    /// 原确认对象。
    pub fn row(&self) -> &Row {
        &self.row
    }
    /// CLI 只可见此处的请求。
    pub fn record(&self) -> &Record {
        &self.next
    }
    /// 重读绑定、策略和上次收据，不接受外部自报授权。
    pub fn check(&self, current: &Row, manual: bool) -> io::Result<()> {
        if !self.created.elapsed().is_ok_and(|v| v.as_secs() < 300)
            || self.before != current.stamp()?
            || (manual && self.next.input.action == Action::Trigger)
        {
            return Err(invalid("远端确认计划已过期或输入、收据、验收保护已变化"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::{
        CheckoutIdentity, DirectoryIdentity, RepoKey, WorkspaceKey,
        documents::{Draft, Kind, Layout},
        remote::Stage,
    };

    /// 构造版本化对象，不触碰磁盘或供应商。
    fn fixture() -> io::Result<Row> {
        let key = WorkspaceKey(Uuid::new_v4());
        let draft = Draft {
            id: "R1".into(),
            title: "样例".into(),
            slug: None,
            tags: Vec::new(),
            kind: Kind::Requirement,
            body: "# 样例\n".into(),
        };
        let layout = Layout::default();
        let (path, raw) = draft.render(key, &layout, 2026).map_err(invalid)?;
        let page = Arc::new(Page::parse(key, &layout, path, raw.into()).map_err(invalid)?);
        let dir = DirectoryIdentity {
            path: "source".into(),
            inode: 3,
            created: None,
        };
        let commit = Oid::parse(&"a".repeat(40)).ok_or_else(|| invalid("fixture"))?;
        let checkout = CheckoutIdentity {
            relative_path: "a".into(),
            git_dir: "a/.git".into(),
            repo: RepoKey {
                workspace: key,
                common: dir.clone(),
            },
        };
        let tree = Binding {
            owner: None,
            checkout,
            location: dir.clone(),
            control: dir,
            branch: "work".into(),
            base: commit.clone(),
            receipt: Uuid::new_v4(),
            claimed: false,
        };
        let adapter = Adapter {
            id: "ci".into(),
            program: "tool".into(),
            project: "project".into(),
            flow: "ci".into(),
            readable: true,
            trigger: true,
            trace: vec![],
        };
        Ok(Row {
            page,
            tree,
            cwd: "a".into(),
            repo: "a".into(),
            adapter,
            prior: None,
            dirty: false,
            commit,
        })
    }

    /// 部署和健康度故意不提供。流水线成功不能填补这些层。
    fn answer(input: &Request) -> io::Result<ResultSet> {
        Ok(serde_json::from_value(
            serde_json::json!({"version":1,"request":input.request,"project":input.project,"flow":input.flow,
            "branch":input.branch,"commit":input.commit,"run":"r42","pipeline":"passed"}),
        )?)
    }

    /// 超时即使前面收到成功行也只能保存可对账的运行号。
    #[test]
    fn timeout_requires_status_before_any_retrigger() -> io::Result<()> {
        let mut row = fixture()?;
        let mut record = prepare(&row, Action::Trigger, SystemTime::UNIX_EPOCH)?;
        let request = record.input.request;
        record.observe(Some(answer(&record.input)?), false);
        assert!(record.pending && record.result.is_none());
        row.prior = Some(record);
        assert!(row.plan(Action::Trigger, false).is_err());
        let mut next = row.plan(Action::Status, false)?.next;
        assert_eq!(next.input.request, request);
        assert_eq!(next.input.run.as_deref(), Some("r42"));
        next.observe(Some(answer(&next.input)?), true);
        assert!(!next.pending);
        assert!(
            next.result
                .as_ref()
                .is_some_and(|v| v.pipeline == Stage::Passed
                    && v.deployment == Stage::Unknown
                    && v.health == Stage::Unknown)
        );
        row.prior = Some(next);
        assert_ne!(
            row.plan(Action::Trigger, false)?.record().input.request,
            request
        );
        Ok(())
    }

    /// 缺运行号、串项目或已知 ID 不符均无法解锁旧请求。
    #[test]
    fn no_run_id_and_foreign_response_remain_unverified() -> io::Result<()> {
        let mut row = fixture()?;
        let mut record = prepare(&row, Action::Trigger, SystemTime::UNIX_EPOCH)?;
        let mut wrong = answer(&record.input)?;
        wrong.run.clear();
        record.observe(Some(wrong), true);
        assert!(record.pending && record.result.is_none());
        let mut foreign = answer(&record.input)?;
        foreign.branch = "other".into();
        record.observe(Some(foreign), true);
        assert!(record.pending && record.input.run.is_none());
        let previous = record.input.request;
        row.prior = Some(record);
        let status = row.plan(Action::Status, false)?;
        assert_eq!(status.record().input.request, previous);
        assert_eq!(status.record().input.action, Action::Status);
        Ok(())
    }

    /// 人工保护和提交漂移都要求撤销旧批准，脏状态仍可只读查询已提交版本。
    #[test]
    fn changed_commit_or_manual_protection_reject_trigger() -> io::Result<()> {
        let mut row = fixture()?;
        let plan = row.plan(Action::Trigger, false)?;
        assert!(plan.check(&row, true).is_err());
        row.commit = Oid::parse(&"b".repeat(40)).ok_or_else(|| invalid("fixture"))?;
        assert!(plan.check(&row, false).is_err());
        row.dirty = true;
        assert!(row.plan(Action::Trigger, false).is_err());
        assert!(row.plan(Action::Status, true).is_ok());
        Ok(())
    }
}
