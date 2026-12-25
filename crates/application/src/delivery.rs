//! 研发需求从任务树到本地交付的确认用例。一次计划仅批准一项动作。
mod gate;
use crate::{
    documents::{DocumentStore, Page, WritePlan},
    invalid,
    policy::Fingerprint,
    review::{self, Stamp},
    trees::task_for,
    validation::{self, Results, Validation},
    work::{self, Action, Decision},
};
use gitspace_domain::{
    delivery::*,
    documents::{DocKey, Workflow},
    history::{Change, GitAction, Oid, Side},
    policy::branch_name,
    trees::{Binding, Task},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// 当前任务树和所有适用目标的实况。磁盘适配器不自行决策。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Observed {
    /// 当前任务尖端。
    pub head: Oid,
    /// 语义索引摘要，提交改变 HEAD 后仍须有相同的文件和模式。
    pub index: Fingerprint,
    /// 已知的远端或标签可达性。
    pub shared: bool,
    /// 清理前是否有被忽略材料。
    pub ignored: bool,
    /// 本轮新增来源。
    pub sources: Vec<Candidate>,
    /// 本地分支、占用和冲突。
    pub destinations: BTreeMap<String, Destination>,
    /// 主检出的状态摘要，冲突时包含工作文件内容。
    pub primary: Fingerprint,
    /// 提交和优选钩子位置。
    pub hooks: [PathBuf; 2],
    /// 钩子及本仓配置输入。
    pub settings: Fingerprint,
}

/// 每仓独立，一格冲突不阻止其他格预览。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    /// 当前任务和远端层次化证据及历史测试来源。
    pub validation: Validation,
    /// 任务身份。
    pub task: Task,
    /// 原始绑定，移除后保留历史。
    pub tree: Binding,
    /// 该仓裁剪和来源结果。
    pub rules: Rules,
    /// 审阅版本及批注核销依据。
    pub review: Option<Stamp>,
    /// 原审阅版本外的审批变化。
    pub approvals: Fingerprint,
    /// 未经推断的实际改动。
    pub changes: Vec<Change>,
    /// 单仓送验阻因。
    pub blockers: Vec<String>,
    /// 验证输入指纹。
    pub input: String,
    /// 工作树及交付目标事实。
    pub actual: Observed,
    /// 已确认的交付记录。
    pub ledger: Ledger,
}
impl Row {
    /// 已移除的仓不再有本地索引，复核保留分支和已核准的收据。
    pub fn valid(&self) -> bool {
        self.blockers.is_empty() && self.input == self.ledger.input && self.ledger.attempt.is_some()
    }
    /// 提交不能由仅编译或零用例结果放行。
    pub fn passed(&self) -> bool {
        self.valid() && self.validation.accepted(&self.ledger, &self.rules)
    }
    /// 同一次核对中每个来源只在一栏出现一次。
    pub fn status(&self, name: &str, oid: &Oid) -> Status {
        let Some(t) = self.ledger.targets.get(name) else {
            return Status::Unknown;
        };
        let tip = self
            .actual
            .destinations
            .get(name)
            .and_then(|d| d.tip.as_ref());
        status(&self.ledger, t, tip, oid)
    }
}

/// 不包含用户草稿的跨仓视图。每次计划和执行都用相同入口重读。
#[derive(Clone, Debug, Serialize)]
pub struct Board {
    /// 需求身份。
    pub key: DocKey,
    /// 主记录状态。
    pub state: String,
    /// 分工仓。
    pub rows: BTreeMap<String, Row>,
    /// 确认时使用的原始版本。
    pub version: Fingerprint,
    /// 生效策略版本。
    pub policy: Option<Uuid>,
}

/// 跨仓读和单仓副作用共用审阅端口。
pub trait DeliveryPort: Results {
    /// 只读查询本轮和选定的目标。removed 只能来自旧收据。
    fn observe(
        &self,
        tree: &Binding,
        targets: &BTreeSet<String>,
        removed: bool,
    ) -> io::Result<Observed>;
    /// 新发布线只能从未包含本轮提交的明确本地起点开始。
    fn clean_base(&self, task: &Task, base: &Oid, tree: &Binding) -> io::Result<bool>;
    /// 执行持锁复核、单步提交和条件写入。
    fn deliver(&self, plan: &Plan) -> io::Result<Arc<Page>>;
}

/// 根据真实分工和受管身份取证，禁止靠外部目录消失推断完成。
pub fn inspect(port: &impl DeliveryPort, page: Arc<Page>) -> io::Result<Board> {
    let doc = &page.document;
    let project = doc
        .project
        .as_ref()
        .filter(|p| p.workflow == Workflow::Development)
        .ok_or_else(|| invalid("请先确认研发分工"))?;
    let mut rows = BTreeMap::new();
    let mut version = None;
    for assignment in &project.repositories {
        let repo = &assignment.repo;
        let (task, policy) = task_for(port, &page, repo)?;
        if !rows.is_empty() && version != policy.version() {
            return Err(invalid("核对时策略发生变化"));
        }
        version = policy.version();
        let settings = &policy.repositories()[0];
        if settings.proposed.conflicted() {
            return Err(invalid(format!("{repo} 仍有配置冲突")));
        }
        let rules = Rules::resolve(&settings.proposed);
        let mut ledger = project
            .delivery
            .as_ref()
            .and_then(|f| f.repos.get(repo))
            .cloned()
            .unwrap_or_default();
        for name in &rules.targets {
            ledger.targets.entry(name.clone()).or_default();
        }
        let targets = ledger.targets.keys().cloned().collect();
        let removed = ledger.finish.as_ref().is_some_and(|f| f.removed);
        let tree = port
            .journal(&task.primary)?
            .task(&task)?
            .cloned()
            .ok_or_else(|| invalid(format!("请先准备 {repo} 的工作树")))?;
        let actual = port.observe(&tree, &targets, removed)?;
        if ledger.targets.contains_key(&tree.branch) {
            return Err(invalid("任务分支不能同时作为自己的目标"));
        }
        let (review, approvals, changes, mut blockers, input) = if removed {
            (
                None,
                Fingerprint::of(&ledger.finish)?,
                vec![],
                vec![],
                ledger.input.clone(),
            )
        } else {
            let r = review::open(port, page.clone(), repo, None, None).map_err(|e| {
                let msg = e.to_string();
                if msg.contains(repo) {
                    e
                } else {
                    io::Error::new(e.kind(), format!("{repo} · {msg}"))
                }
            })?;
            if r.tree != tree
                || r.facts.stamp.head != actual.head
                || r.facts.stamp.policy != settings.config
            {
                return Err(invalid("取证期间任务发生变化，请重读"));
            }
            let input = validation::fingerprint(&page, &tree, &settings.config, &actual.index)?;
            let blockers = r.blockers();
            (
                Some(r.facts.stamp),
                Fingerprint::of(&(&r.book, r.notes))?,
                r.facts.changes,
                blockers,
                input,
            )
        };
        if let Some(done) = &ledger.finish
            && (done.receipt != tree.receipt
                || done.head != actual.head
                || done.branch != tree.branch)
        {
            blockers.push("清理后保留的分支或身份发生变化".into())
        }
        let mut row = Row {
            validation: Validation::default(),
            task,
            tree,
            rules,
            review,
            approvals,
            changes,
            blockers,
            input,
            actual,
            ledger,
        };
        row.validation = validation::inspect(port, &page, &row, &settings.proposed)?;
        rows.insert(repo.clone(), row);
    }
    Ok(Board {
        key: doc.key.clone(),
        state: doc.state.clone().ok_or_else(|| invalid("缺少状态"))?,
        rows,
        version: page.version.clone(),
        policy: version,
    })
}

/// UI 和协议都不能直接传入计划的目标状态或 Git 参数。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    /// 所有必选仓准备就绪。
    Start,
    /// 把本轮审阅输入固定到当前版本。
    Submit,
    /// 记录通过、打回或未验证证据。
    Record(ResultKind, String),
    /// 按真实任务 ID 和操作号采用收据。
    Adopt(String, Uuid),
    /// 单轨提交。
    Commit(Track, String, String),
    /// 外部提交由人工核实来源。
    Account(Oid, Track, String),
    /// 本人确认从未共享。
    Undo(Oid),
    /// 增加已有目标，或者从精确基线新建。
    Target(String, Option<Oid>),
    /// 明确无需目标的原因。
    Local(String),
    /// 人工确认目标当前内容与已审来源一致。
    Verify(String, Oid, String),
    /// 单格优选。
    Pick(String, Oid),
    /// 解决本次拥有的冲突。
    Resolve(String, PathBuf, Choice),
    /// 继续优选。
    Continue(String),
    /// 中止优选。
    Abort(String),
    /// 明确保留或删除。
    Finish(bool, String),
}
impl Event {
    /// 不将下一步意图误标为已成功。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Start => "准备完毕",
            Self::Submit => "送验",
            Self::Record(ResultKind::Failed, _) => "打回实施",
            Self::Record(..) => "记录验收",
            Self::Adopt(..) => "采用本轮任务结果",
            Self::Commit(Track::Tests, ..) => "提交测试",
            Self::Commit(..) => "提交业务",
            Self::Account(..) => "核对外部提交",
            Self::Undo(..) => "软撤回未共享提交",
            Self::Target(_, Some(_)) => "创建发布线",
            Self::Target(..) => "增加交付目标",
            Self::Local(_) => "确认仅本地交付",
            Self::Verify(..) => "核实目标内容",
            Self::Pick(..) => "拣选这一笔",
            Self::Resolve(..) => "解决冲突文件",
            Self::Continue(..) => "继续本次拣选",
            Self::Abort(..) => "放弃本次拣选",
            Self::Finish(true, _) => "删树保分支",
            Self::Finish(false, _) => "确认保留工作树",
        }
    }
}

/// 单次批准。UI 只能持有原始提案，不能改写复核结果。
#[derive(Clone, Debug)]
pub struct Plan {
    page: Arc<Page>,
    board: Board,
    repo: String,
    event: Event,
    change: Update,
    command: Option<Command>,
    digest: Fingerprint,
    created: SystemTime,
}

/// Git 已回读后的可恢复记录。只允许同一需求原文补写。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Update {
    /// 交付记录。
    pub flow: Flow,
    /// 目标状态。
    pub state: String,
    /// 已有的验收记录满足条件。
    pub passed: bool,
    /// 必须匹配的主记录版本。
    pub before: Fingerprint,
    /// 必须匹配的策略版本。
    pub policy: Option<Uuid>,
    /// 需要补写的单次确认标识。
    pub plan: Fingerprint,
    /// 确认前的登记版本。
    pub registration: Uuid,
    /// 重试时复用相同时间。
    pub at: SystemTime,
}

impl Update {
    /// 生成与立项共用的主记录、版本前像和独立决策收据。
    pub fn write(&self, store: &impl DocumentStore, page: Arc<Page>) -> io::Result<WritePlan> {
        let key = page.document.key.workspace;
        if page.version != self.before || store.workspace() != key {
            return Err(invalid("主记录已变，不能重放交付记录"));
        }
        let project = page
            .document
            .project
            .as_ref()
            .ok_or_else(|| invalid("缺少原立项"))?;
        let raw = project
            .deliver(
                &page.raw,
                store.layout(),
                &self.state,
                &self.flow,
                self.passed,
            )
            .map_err(invalid)?;
        let after = Arc::new(
            Page::parse(key, store.layout(), page.path.clone(), raw.into()).map_err(invalid)?,
        );
        let decision = Decision {
            schema_version: 1,
            operation: self.flow.operation,
            workspace: key,
            registration: self.registration,
            policy: self.policy,
            action: Action::Advance,
            plan: self.plan.clone(),
            before: Some(page.version.clone()),
            after: after.version.clone(),
            scope: work::scope(&after)?,
            approval: None,
            at: self.at,
        };
        Ok(WritePlan {
            before: Some(page),
            after,
            decision: Some(decision),
        })
    }
}

/// 窗口传入的是上次显示的完整计划输入，不能在点击期间静默升级版本。
pub fn prepare(
    port: &impl DeliveryPort,
    page: Arc<Page>,
    shown: &Board,
    repo: &str,
    event: Event,
) -> io::Result<Plan> {
    let board = inspect(port, page.clone())?;
    if Fingerprint::of(&board)? != Fingerprint::of(shown)? {
        return Err(invalid("工作树、目标或原文已变，请先刷新"));
    }
    Plan::build(
        port,
        page,
        board,
        repo,
        event,
        Uuid::new_v4(),
        SystemTime::now(),
    )
}

impl Plan {
    /// 用于确认卡和持锁复查。
    pub fn page(&self) -> &Arc<Page> {
        &self.page
    }
    /// 当前分工。
    pub fn row(&self) -> &Row {
        &self.board.rows[&self.repo]
    }
    /// 当前仓名。
    pub fn repo(&self) -> &str {
        &self.repo
    }
    /// 本次被批准的唯一动作。
    pub fn event(&self) -> &Event {
        &self.event
    }
    /// 具体 Git 副作用，文档变更没有命令。
    pub fn command(&self) -> Option<&Command> {
        self.command.as_ref()
    }
    /// 只读预览操作号。
    pub fn operation(&self) -> Uuid {
        self.change.flow.operation
    }
    /// 提交前的副作用说明。
    pub fn summary(&self) -> String {
        let r = self.row();
        let scope = format!(
            "{} · {} · {} → {}",
            self.board.key.id, self.repo, self.board.state, self.change.state
        );
        let detail = match &self.command {
            Some(Command::Commit(track, msg, paths)) => format!(
                "{} · {} · 仅提交列出的文件\n{}\n{paths:?}\n将按仓配置运行钩子 {}",
                r.tree.branch,
                track.label(),
                msg,
                r.actual.hooks[1].display()
            ),
            Some(Command::Undo(parent)) => format!(
                "确认是本人从未发布的提交。{} → {}，以下路径回到暂存区，原文件保留\n{:?}",
                r.actual.head.as_str(),
                parent.as_str(),
                r.actual.sources.last().map(|s| &s.paths)
            ),
            Some(Command::Create(name, oid)) => format!(
                "从 {} 新建 {name}，不切换检出。请确认该起点不含私有内容。",
                oid.as_str()
            ),
            Some(Command::Remove) => format!(
                "确认已停止占用进程。仅移除 {}，保留分支 {} 和 {}",
                r.tree.checkout.relative_path.display(),
                r.tree.branch,
                r.actual.head.as_str()
            ),
            Some(cmd) => format!(
                "{cmd:?}\n将操作主目录，选边会覆盖当前冲突文件，放弃会放弃本次解决结果。继续或拣选可能运行钩子 {}",
                r.actual.hooks[0].display()
            ),
            None => match &self.event {
                Event::Adopt(key, _) => format!(
                    "{} · 采用工具收据，仍须独立核对人工验收",
                    r.validation
                        .checks
                        .get(key)
                        .map(|c| c.description.as_str())
                        .unwrap_or_default()
                ),
                _ => format!("{:?} · 仅条件保存主记录与决定", self.event),
            },
        };
        format!("{scope}\n{detail}\n版本 {}", self.digest.0)
    }

    /// 同时持有登记和仓锁后重读全部批准依据，拒绝 stale UI。
    pub fn recheck(&self, port: &impl DeliveryPort) -> io::Result<()> {
        if self.created.elapsed().map_err(io::Error::other)? > Duration::from_secs(300) {
            return Err(invalid("交付计划已过期"));
        }
        let board = inspect(port, self.page.clone())?;
        let now = Self::build(
            port,
            self.page.clone(),
            board,
            &self.repo,
            self.event.clone(),
            self.operation(),
            self.created,
        )?;
        if now.digest != self.digest {
            return Err(invalid("批准后输入已变，拒绝执行"));
        }
        Ok(())
    }

    /// 只在 Git 回读成功后生成目标映射。部分失败不覆盖前一格的成功记录。
    pub fn completed(&self, after: Option<&Observed>) -> io::Result<Update> {
        let mut update = self.change.clone();
        let Some(cmd) = &self.command else {
            return Ok(update);
        };
        let r = self.row();
        if matches!(cmd, Command::Remove) {
            return Ok(update);
        }
        let now = after.ok_or_else(|| invalid("缺失 Git 回读"))?;
        let ledger = update
            .flow
            .repos
            .get_mut(&self.repo)
            .ok_or_else(|| invalid("交付范围缺失"))?;
        let at = self
            .created
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let error = || invalid("执行结果与批准不符，请复审并对账，不能重复 Git 动作");
        match cmd {
            Command::Commit(track, message, paths) => {
                let last = now.sources.last().ok_or_else(error)?;
                if !commit_matches(
                    last,
                    &r.actual.head,
                    &r.actual.index,
                    &now.index,
                    message,
                    paths,
                ) || now.head != last.oid
                    || r.rules.classify(paths, message).map_err(invalid)? != *track
                {
                    return Err(error());
                }
                ledger.sources.push(Source {
                    oid: last.oid.clone(),
                    track: *track,
                    owned: true,
                    reason: format!("人工确认{}轨道", track.label()),
                });
            }
            Command::Undo(oid) if now.head != *oid || now.index != r.actual.index => {
                return Err(error());
            }
            Command::Create(name, oid)
                if now.destinations.get(name).and_then(|d| d.tip.as_ref()) != Some(oid) =>
            {
                return Err(error());
            }
            Command::Pick(name, source)
            | Command::Continue(name, source)
            | Command::Abort(name, source)
            | Command::Resolve(name, source, ..) => {
                let dest = now.destinations.get(name).ok_or_else(error)?;
                let tip = dest.tip.as_ref().ok_or_else(error)?;
                let before = r.actual.destinations[name].tip.as_ref().ok_or_else(error)?;
                let t = ledger.targets.get_mut(name).ok_or_else(error)?;
                if let Command::Resolve(_, _, path, _) = cmd {
                    if dest.picking.as_ref() != Some(source)
                        || tip != before
                        || dest.conflicts.iter().any(|c| c.path == *path)
                    {
                        return Err(error());
                    }
                } else if matches!(cmd, Command::Abort(..)) {
                    if tip != before || dest.operation.is_some() || !dest.changes.is_empty() {
                        return Err(error());
                    }
                    t.conflict = None;
                } else if dest.picking.as_ref() == Some(source)
                    && tip == before
                    && !dest.conflicts.is_empty()
                {
                    t.conflict = Some(Conflict {
                        operation: self.operation(),
                        before: before.clone(),
                        source: source.clone(),
                        paths: dest.changes.iter().map(|c| c.path.clone()).collect(),
                    });
                    update
                        .flow
                        .log
                        .push(format!("{name} · {} · 冲突暂停", source.as_str()));
                } else {
                    if tip == before || !dest.changes.is_empty() || dest.operation.is_some() {
                        return Err(error());
                    }
                    t.conflict = None;
                    for old in &mut t.results {
                        if old.checked == *before {
                            old.checked = tip.clone();
                            old.at = at
                        }
                    }
                    t.results.push(Mapping {
                        source: source.clone(),
                        applied: Some(tip.clone()),
                        checked: tip.clone(),
                        reason: "本次拣选已回读".into(),
                        at,
                    });
                }
            }
            _ => (),
        }
        Ok(update)
    }
}

/// 只有消息、路径、父提交及语义索引完全一致才可保留验收依据。
fn commit_matches(
    actual: &Candidate,
    parent: &Oid,
    before: &Fingerprint,
    after: &Fingerprint,
    message: &str,
    paths: &BTreeSet<PathBuf>,
) -> bool {
    before == after
        && actual.parent.as_ref() == Some(parent)
        && actual.message == message
        && &actual.paths == paths
}

/// 受管研发需求进入实施中（`Event::Start`: `new → active`）的可预览结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartImplementationPreview {
    /// 需求编号。
    pub req_id: String,
    /// 当前主状态。
    pub current_state: String,
    /// 目标主状态（固定为 `"active"`）。
    pub target_state: String,
    /// 已核实绑定且磁盘存在的受管工作树仓库列表。
    pub managed_ready_repos: Vec<String>,
    /// 立项时登记的全部责任仓库。
    pub assigned_repos: Vec<String>,
    /// 当前是否满足自动/显式进入实施中条件。
    pub can_start: bool,
    /// 是否已经处于实施中（幂等命中）。
    pub already_active: bool,
    /// 若不可推进，返回明确原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 集中判定受管研发需求是否满足进入实施中（`Event::Start`: `new → active`）条件。
pub fn evaluate_managed_start(
    page: &Page,
    approved: bool,
    ready_repos: Vec<String>,
) -> StartImplementationPreview {
    let req_id = page.document.key.id.clone();
    let current_state = page.document.state.as_deref().unwrap_or("new").to_owned();
    let Some(project) = page.document.project.as_ref() else {
        return StartImplementationPreview {
            req_id,
            current_state,
            target_state: "active".into(),
            managed_ready_repos: vec![],
            assigned_repos: vec![],
            can_start: false,
            already_active: false,
            reason: Some("需求尚未正式立项".into()),
        };
    };
    if project.workflow != Workflow::Development {
        return StartImplementationPreview {
            req_id,
            current_state,
            target_state: "active".into(),
            managed_ready_repos: vec![],
            assigned_repos: vec![],
            can_start: false,
            already_active: false,
            reason: Some("仅受管研发需求支持进入实施中".into()),
        };
    }
    let assigned_repos: Vec<String> = project
        .repositories
        .iter()
        .map(|r| r.repo.clone())
        .collect();
    let already_active = current_state == "active";
    let (can_start, reason) = if already_active {
        (false, None)
    } else if current_state != "new" {
        (
            false,
            Some(format!("当前状态为 {current_state}，无需或不可从 new 推进")),
        )
    } else if !approved {
        (false, Some("立项收据核验未通过，禁止推进".into()))
    } else if ready_repos.is_empty() {
        (
            false,
            Some("尚无已绑定的受管工作树，请先按需创建工作树".into()),
        )
    } else {
        (true, None)
    };
    StartImplementationPreview {
        req_id,
        current_state,
        target_state: "active".into(),
        managed_ready_repos: ready_repos,
        assigned_repos,
        can_start,
        already_active,
        reason,
    }
}

/// 构造受管研发需求从 `new` 推进到 `active` 的正式交付写计划与 `Decision(Action::Advance)` 收据。
/// 只要求至少 1 个受管工作树已就绪（按需建树，不强制创建无需修改仓库的工作树）。
pub fn build_start_write_plan(
    store: &impl work::WorkStore,
    page: Arc<Page>,
    registration: Uuid,
    policy: Option<Uuid>,
    ready_repos: &[String],
    at: SystemTime,
) -> io::Result<WritePlan> {
    let key = page.document.key.workspace;
    if store.workspace() != key {
        return Err(invalid("跨工作区操作被拒绝"));
    }
    if page.document.kind != gitspace_domain::documents::Kind::Requirement {
        return Err(invalid("目标文档不是需求"));
    }
    let project = page
        .document
        .project
        .as_ref()
        .filter(|p| p.workflow == Workflow::Development)
        .ok_or_else(|| invalid("仅受管研发需求可进入实施中"))?;
    if !store.approved(&page)? {
        return Err(invalid("需求立项收据无效，拒绝推进状态"));
    }
    if page.document.state.as_deref() != Some("new") {
        return Err(invalid(format!(
            "仅 `new` 状态可推进至 `active`（当前为 {}）",
            page.document.state.as_deref().unwrap_or("unknown")
        )));
    }
    if ready_repos.is_empty() {
        return Err(invalid("尚无已绑定的受管工作树，请先按需创建工作树"));
    }
    let mut flow = project.delivery.clone().unwrap_or_default();
    flow.operation = Uuid::new_v4();
    for repo in ready_repos {
        flow.repos.entry(repo.clone()).or_default();
    }
    flow.log.push(format!(
        "受管工作树就绪（{}），进入实施中（Event::Start）",
        ready_repos.join("、")
    ));
    let digest = Fingerprint::of(&("event_start", &page.document.key, ready_repos))?;
    let update = Update {
        flow,
        state: "active".into(),
        passed: false,
        before: page.version.clone(),
        policy,
        plan: digest,
        registration,
        at,
    };
    update.write(store, page)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 钩子改写消息、增删文件、额外提交及改写索引都要拒绝沿用原批准。
    #[test]
    fn hook_drift_invalidates_verification() -> io::Result<()> {
        let parent = Oid::parse(&"1".repeat(40)).ok_or_else(|| invalid("缺少父对象"))?;
        let original = Candidate {
            oid: Oid::parse(&"2".repeat(40)).ok_or_else(|| invalid("缺少对象"))?,
            parent: Some(parent.clone()),
            message: "sample\n\ndetails".into(),
            paths: ["src/a".into()].into(),
        };
        let index = Fingerprint::bytes(b"approved");
        let allowed = |c: &Candidate, hash: &Fingerprint| {
            commit_matches(c, &parent, &index, hash, &original.message, &original.paths)
        };
        assert!(allowed(&original, &index));
        assert!(!allowed(&original, &Fingerprint::bytes(b"rewritten")));
        for changed in [
            Candidate {
                message: "different".into(),
                ..original.clone()
            },
            Candidate {
                paths: ["src/b".into()].into(),
                ..original.clone()
            },
            Candidate {
                parent: None,
                ..original.clone()
            },
        ] {
            assert!(!allowed(&changed, &index))
        }
        Ok(())
    }
}
