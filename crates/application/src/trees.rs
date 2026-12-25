//! 需求内的受管工作树。一个批准只消费一个可核对步骤，后继步骤始终重新取证。

use crate::{
    Catalog,
    documents::Page,
    history::HistoryReader,
    invalid,
    policy::{Fingerprint, PolicyStore, preview_scoped_policy},
};
use gitspace_domain::{
    CheckoutIdentity, DirectoryIdentity, Head,
    history::{GitAction, History, Oid},
    policy::{Method, Placement},
    trees::{Baseline, Binding, Layout, Task, available, safe_relative},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// 每一步都先写开始证据，未回写结果时不可推测成败。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResultState {
    /// 已写入开始凭据，结果未知。
    Started,
    /// 已回读或取得明确退出结果。
    Verified,
    /// 明确失败，可在重新检查后另行批准。
    Failed,
}

/// 审计不保存命令、环境正文或远端地址。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// 单次批准标识。
    pub operation: Uuid,
    /// 本轮仓身份摘要。
    pub task: Fingerprint,
    /// 批准的计划摘要。
    pub plan: Fingerprint,
    /// 稳定步骤名。
    pub step: String,
    /// 步骤参数摘要。
    pub signature: Fingerprint,
    /// 执行证据。
    pub state: ResultState,
    /// 发起时间。
    pub at: SystemTime,
    /// 成功时的对象。
    pub after: Option<Oid>,
}

/// 按仓互斥的受管记录。不能由缓存或扫描结果反推。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    /// 由受控操作创建的绑定。
    pub bindings: Vec<Binding>,
    /// 每步操作的不可混用凭据。
    pub steps: Vec<Receipt>,
}

impl Journal {
    /// 成功过的步骤只认原始参数。未知结果和变参都不得悄悄重跑。
    pub fn completed(
        &self,
        scope: &Fingerprint,
        key: &str,
        signature: &Fingerprint,
    ) -> io::Result<bool> {
        for prior in self
            .steps
            .iter()
            .filter(|s| s.task == *scope && s.step == key)
        {
            match prior.state {
                ResultState::Started => {
                    return Err(invalid(format!(
                        "操作 {} 结果未知，须核对现场",
                        prior.operation
                    )));
                }
                ResultState::Verified if &prior.signature != signature => {
                    return Err(invalid(format!(
                        "{key} 已按其他参数完成，请保留原结果并重新核对"
                    )));
                }
                ResultState::Verified => return Ok(true),
                ResultState::Failed => {}
            }
        }
        Ok(false)
    }

    /// 只有当前立项、仓与轮次的已核实映射可以复用。
    pub fn task(&self, task: &Task) -> io::Result<Option<&Binding>> {
        let mut all = self
            .bindings
            .iter()
            .filter(|b| b.owner.as_ref() == Some(task));
        let one = all.next();
        if all.next().is_some() {
            return Err(invalid("同一仓存在多个任务绑定，请先核对"));
        }
        Ok(one)
    }

    /// 重复确认同一请求仅返回原始结果，不执行任何命令。
    pub fn replay(&self, operation: Uuid, plan: &Fingerprint) -> io::Result<Option<Receipt>> {
        let Some(r) = self.steps.iter().find(|r| r.operation == operation) else {
            return Ok(None);
        };
        if &r.plan != plan {
            return Err(invalid("同一操作号的参数已变化"));
        }
        if r.state != ResultState::Verified {
            return Err(invalid("原操作未核实成功，请核对后重做预览"));
        }
        Ok(Some(r.clone()))
    }
}

/// 仅读取指定远端跟踪引用，获取后必须再次核对新基线。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tracking {
    /// 已配置远端名。
    pub remote: String,
    /// 目标分支。
    pub branch: String,
    /// 地址校验摘要。
    pub endpoint: Fingerprint,
}

/// 每步均有明确对象，不存在运行任意 shell 文本的操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Step {
    /// 建立固定模板。
    Fixed(PathBuf),
    /// 只取指定跟踪分支。
    Fetch(Tracking),
    /// 仅引用快进。
    Advance,
    /// 受管目录同步。
    Synchronize(CheckoutIdentity, Method),
    /// 派生任务分支及挂载。
    Create,
    /// 逐个复制或链接已核对白名单文件。
    Seed(PathBuf, bool, Fingerprint),
    /// 显式初始化。
    Initialize(Vec<String>),
    /// 工具链安装。
    Install(Vec<String>),
    /// 已可复用，无需写入。
    Ready,
}

impl Step {
    /// 提示具体的单次动作。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Fixed(_) => "建立固定模板",
            Self::Fetch(_) => "获取上游",
            Self::Advance => "快进模板引用",
            Self::Synchronize(..) => "同步模板",
            Self::Create => "创建任务树",
            Self::Seed(_, false, _) => "复制白名单文件",
            Self::Seed(_, true, _) => "建立白名单软链",
            Self::Initialize(_) => "执行初始化",
            Self::Install(_) => "执行安装",
            Self::Ready => "任务树已就绪",
        }
    }
    /// 幂等判定按步骤语义和具体文件拆分。
    pub fn key(&self) -> io::Result<String> {
        Ok(match self {
            Self::Fixed(_) => "fixed".into(),
            Self::Fetch(_) => "fetch".into(),
            Self::Advance | Self::Synchronize(..) => "sync".into(),
            Self::Create => "create".into(),
            Self::Seed(path, ..) => format!("seed-{}", Fingerprint::of(path)?.0),
            Self::Initialize(_) => "initialize".into(),
            Self::Install(_) => "install".into(),
            Self::Ready => "ready".into(),
        })
    }
}

/// 单仓、单步骤的不可变预览。仅应用层可以将它封装成可执行的请求。
#[derive(Debug, Clone)]
pub struct TreePlan {
    page: Arc<Page>,
    reopen: Option<bool>,
    sync: bool,
    created: SystemTime,
    request: Uuid,
    data: TreeData,
    digest: Fingerprint,
}

/// 可供页面和协议取用的说明，不含授权。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TreeData {
    /// 重开时同时保留原基线、已交付的尖端与新树实际起点。
    pub origin: Option<gitspace_domain::documents::Origin>,
    /// 当前模板或上游的候选起点，供重开时比较。
    pub alternative: Option<Baseline>,
    /// 需求轮次和物理仓。
    pub task: Task,
    /// 本区位置。
    pub root: PathBuf,
    /// 拟建路径和初始化参数。
    pub layout: Layout,
    /// 首次创建前选定的基线。
    pub base: Option<Baseline>,
    /// 已核对的任务树。
    pub tree: Option<Binding>,
    /// 本次唯一可确认动作。
    pub step: Step,
    /// 实际输入摘要。
    pub state: Fingerprint,
    /// 配置及来源摘要。
    pub config: Fingerprint,
    /// 当前仓本轮执行记录。
    pub previous: Vec<Receipt>,
    /// 所查位置的修改数量。
    pub changes: usize,
    /// 本仓本轮允许保存文本前像的字节数，零表示禁用。
    pub snapshot_limit: usize,
}

impl TreePlan {
    /// 只读计划内容。
    pub fn data(&self) -> &TreeData {
        &self.data
    }
    /// 签名绑定仓、轮次、配置、原文和计划输入。
    pub fn digest(&self) -> &Fingerprint {
        &self.digest
    }
    /// 确认前不会写入的随机操作号。
    pub fn operation(&self) -> Uuid {
        self.request
    }
}

/// 白名单初始化文件的核对结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedCheck {
    /// 目标工作树中尚未落盘该文件，需由 `Step::Seed` 从主仓复制或链接。
    Pending(Fingerprint),
    /// 目标工作树中已存在经安全核验的忽略文件或预期软链，无需覆盖。
    Satisfied(Fingerprint),
}

/// 实际位置、文件及 Git 写入都经本地端口，不经 UI。
pub trait TreePort: HistoryReader {
    /// 仅读取活动区。
    fn catalog(&self) -> &Catalog;
    /// 策略存储复用现有登记。
    fn policies(&self) -> &impl PolicyStore;
    /// 核对磁盘主记录和立项决定，不能只信输入中的 ID。
    fn verify_page(&self, page: &Page) -> io::Result<()>;
    /// 只读受管记录。
    fn journal(&self, primary: &CheckoutIdentity) -> io::Result<Journal>;
    /// 核对路径归属、软链、嵌套和占用。
    fn vacant(&self, task: &Task, path: &Path) -> io::Result<()>;
    /// 读取白名单文件摘要和目标跟踪情况，已完成或已存在经核验的忽略目标时只核对，不重新复制。
    fn seed_input(
        &self,
        task: &Task,
        tree: Option<&Binding>,
        path: &Path,
        link: bool,
        done: bool,
    ) -> io::Result<SeedCheck>;
    /// 允许获取的远端地址只返回摘要，绝不复制 URL 或凭据。
    fn endpoint(&self, primary: &CheckoutIdentity, remote: &str) -> io::Result<Fingerprint>;
    /// 进程启动前核实受管树的索引、变更、工具清单与锁文件。
    fn command_input(&self, tree: &Binding) -> io::Result<Fingerprint>;
    /// 锁内重算预览并提交一步，先保存开始证据，后执行与复查。
    fn apply_tree(&self, command: ApprovedTree<'_>) -> io::Result<Receipt>;
}

/// 构造需求业务上下文。旧轮次或同名异仓不能只通过字符串验证。
pub fn task_for(
    port: &impl TreePort,
    page: &Page,
    repo: &str,
) -> io::Result<(Task, crate::policy::PolicyPlan)> {
    scoped_task(port, page, repo, false)
}

/// 只允许明确的重开预览读取已冻结的分工，普通审阅和交付不得改写旧轮。
fn scoped_task(
    port: &impl TreePort,
    page: &Page,
    repo: &str,
    reopen: bool,
) -> io::Result<(Task, crate::policy::PolicyPlan)> {
    use gitspace_domain::documents::Workflow;
    port.verify_page(page)?;
    let doc = &page.document;
    if (doc.state.as_deref() == Some("done")) != reopen {
        return Err(invalid("已完成的轮次已冻结，请先重开"));
    }
    let work = doc
        .project
        .as_ref()
        .filter(|p| p.workflow == Workflow::Development && p.closure.is_none())
        .ok_or_else(|| invalid("仅已立项且尚未结案的研发需求可使用任务树"))?;
    let item = work
        .repositories
        .iter()
        .find(|i| i.repo == repo)
        .ok_or_else(|| invalid("仓不属于本轮分工"))?;
    let plan = preview_scoped_policy(
        port.policies(),
        port,
        port.catalog(),
        &[(repo.into(), item.overrides.clone())].into(),
    )?;
    let primary = plan
        .repositories()
        .first()
        .ok_or_else(|| invalid("仓未登记"))?
        .checkout
        .clone();
    if doc.key.workspace != primary.repo.workspace || Fingerprint::of(&primary)?.0 != item.checkout
    {
        return Err(invalid("仓或需求身份发生变化"));
    }
    let task = Task {
        key: doc.key.clone(),
        opened: work.opened_by,
        round: doc.round.ok_or_else(|| invalid("轮次缺失"))?,
        primary,
    };
    Ok((task, plan))
}

/// 不通过名称认领已有分支。只读复用已证明归属的任务树。
pub fn preview_tree(
    port: &impl TreePort,
    page: Arc<Page>,
    repo: &str,
    sync: bool,
) -> io::Result<TreePlan> {
    preview_scope(port, page, repo, sync, None)
}

/// 重开按上轮保留点或当前配置预览。所有真实步骤仍复用原建树和初始化端口。
pub fn preview_reopen(
    port: &impl TreePort,
    page: Arc<Page>,
    repo: &str,
    configured: bool,
) -> io::Result<TreePlan> {
    preview_scope(port, page, repo, false, Some(configured))
}

/// 两种入口共用物理身份、策略、步骤收据及落盘前重检。
fn preview_scope(
    port: &impl TreePort,
    page: Arc<Page>,
    repo: &str,
    sync: bool,
    reopen: Option<bool>,
) -> io::Result<TreePlan> {
    let (mut task, policy) = scoped_task(port, &page, repo, reopen.is_some())?;
    let row = &policy.repositories()[0];
    let journal = port.journal(&task.primary)?;
    let (origin, alternative) = if let Some(configured) = reopen {
        let old = journal
            .task(&task)?
            .ok_or_else(|| invalid("未找到上一轮的本区受管绑定"))?;
        let history = port.history(&task.primary, None, 1)?;
        let base = Baseline::resolve(&history, &row.proposed, false).ok();
        let origin = crate::rounds::verify_origin(
            port,
            &page,
            repo,
            old,
            &history,
            base.as_ref(),
            configured,
        )?;
        task.round = task
            .round
            .checked_add(1)
            .ok_or_else(|| invalid("轮次溢出"))?;
        (Some(origin), base)
    } else {
        (None, None)
    };
    let layout = Layout::resolve_with_slug(
        &task,
        page.document.slug.as_deref(),
        Some(page.document.title.as_str()),
        &row.proposed,
    )
    .map_err(invalid)?;
    let scope = Fingerprint::of(&task)?;
    let previous = journal
        .steps
        .iter()
        .filter(|s| s.task == scope)
        .cloned()
        .collect::<Vec<_>>();
    if previous.iter().any(|r| r.state == ResultState::Started) {
        return Err(invalid(
            "上次执行中断，未取得最终凭据，请核对现场，禁止自动重试",
        ));
    }
    let root = port.catalog().find(task.key.workspace)?.root.path.clone();
    let tree = journal.task(&task)?.cloned();
    let mut data = TreeData {
        origin,
        alternative,
        task,
        layout,
        base: None,
        tree,
        root,
        step: Step::Ready,
        config: row.config.clone(),
        state: row.inputs.clone(),
        previous,
        changes: 0,
        snapshot_limit: row
            .proposed
            .fields
            .get("review.snapshot_bytes")
            .filter(|v| !v.disabled && v.conflict.is_none())
            .and_then(|v| v.values.first())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
    };
    if let Some(b) = &data.tree {
        if !b.claimed
            && (b.branch != data.layout.branch || b.checkout.relative_path != data.layout.path)
        {
            return Err(invalid("现有任务绑定与当前目录或分支规则不符，未自动改绑"));
        }
        let h = port.history(&b.checkout, None, 1)?;
        if let Some(o) = &mut data.origin {
            if h.oid.as_ref() != Some(&b.base) || h.status.operation.is_some() {
                return Err(invalid("准备中的新轮分支已移动或有其他操作"));
            }
            o.next = b.base.clone();
            crate::rounds::check_tests(port, &data.task.primary, o)?;
        }
        data.changes = h.status.changes.len();
        data.state = Fingerprint::of(&h)?;
        data.step = next_init(port, &data, &journal, &scope)?;
        if matches!(data.step, Step::Initialize(_) | Step::Install(_)) {
            if h.status.operation.is_some() {
                return Err(invalid("任务树有未完成的 Git 操作"));
            }
            data.state = Fingerprint::of(&(&data.state, port.command_input(b)?))?;
        }
    } else {
        let h = port.history(&data.task.primary, None, 1)?;
        data.changes = h.status.changes.len();
        available(&h, &data.layout, &data.root).map_err(invalid)?;
        port.vacant(&data.task, &data.layout.path)?;
        let files = data
            .layout
            .files
            .iter()
            .map(|(path, link)| {
                port.seed_input(&data.task, None, path, *link, false)
                    .map(|check| match check {
                        SeedCheck::Pending(fp) | SeedCheck::Satisfied(fp) => fp,
                    })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut base = if let Some(origin) = &data.origin
            && reopen == Some(false)
        {
            Baseline {
                name: origin.branch.clone(),
                oid: origin.tip.clone(),
                upstream: origin.branch.clone(),
                source: origin.tip.clone(),
                placement: Placement::Upstream,
                method: None,
                optional: false,
                suggested: false,
            }
        } else {
            Baseline::resolve(&h, &row.proposed, sync).map_err(invalid)?
        };
        let (step, extra) = next_mount(port, &data, &h, &mut base, &journal, &scope)?;
        if let Some(action) = match step {
            Step::Fetch(_) => Some(GitAction::Fetch),
            Step::Synchronize(..) | Step::Advance => Some(GitAction::Merge),
            Step::Create => Some(GitAction::NewBranch),
            _ => None,
        } && !row.proposed.fields.get("git.actions").is_some_and(|r| {
            !r.disabled && r.conflict.is_none() && r.values.iter().any(|s| s == action.key())
        }) {
            return Err(invalid(format!("当前策略禁止{}", action.label())));
        }
        data.state = Fingerprint::of(&(&h, extra, files))?;
        data.step = step;
        data.base = Some(base);
    }
    let digest = Fingerprint::of(&(&data, &page.version, policy.digest(), &journal))?;
    Ok(TreePlan {
        reopen,
        data,
        page,
        sync,
        request: Uuid::new_v4(),
        created: SystemTime::now(),
        digest,
    })
}

/// 安装失败不会重跑初始化。已执行文件操作仍核对实际内容和来源。
fn next_init(
    port: &impl TreePort,
    data: &TreeData,
    journal: &Journal,
    scope: &Fingerprint,
) -> io::Result<Step> {
    for (path, link) in &data.layout.files {
        let key = format!("seed-{}", Fingerprint::of(path)?.0);
        let done = data
            .previous
            .iter()
            .any(|r| r.step == key && r.state == ResultState::Verified);
        match port.seed_input(&data.task, data.tree.as_ref(), path, *link, done)? {
            SeedCheck::Satisfied(digest) => {
                if done {
                    let step = Step::Seed(path.clone(), *link, digest);
                    let _ = journal.completed(scope, &key, &Fingerprint::of(&step)?)?;
                }
            }
            SeedCheck::Pending(digest) => {
                let step = Step::Seed(path.clone(), *link, digest);
                if !journal.completed(scope, &key, &Fingerprint::of(&step)?)? {
                    return Ok(step);
                }
            }
        }
    }
    for cmd in [
        data.layout.initialize.clone().map(Step::Initialize),
        data.layout.installer.clone().map(Step::Install),
    ]
    .into_iter()
    .flatten()
    {
        if !journal.completed(scope, &cmd.key()?, &Fingerprint::of(&cmd)?)? {
            return Ok(cmd);
        }
    }
    Ok(Step::Ready)
}

/// 已存在远端跟踪时，先独立批准获取，后继计划才可接受新的来源对象。
fn next_mount(
    port: &impl TreePort,
    data: &TreeData,
    h: &History,
    base: &mut Baseline,
    journal: &Journal,
    scope: &Fingerprint,
) -> io::Result<(Step, Option<Fingerprint>)> {
    let primary = &data.task.primary;
    let checkout = match &base.placement {
        Placement::Upstream => return Ok((Step::Create, None)),
        Placement::MainCheckout => Some(primary),
        Placement::RefOnly => None,
        Placement::FixedTree(path) => {
            if path.starts_with(&data.layout.path) || data.layout.path.starts_with(path) {
                return Err(invalid("模板与任务路径重叠"));
            }
            let found = journal
                .bindings
                .iter()
                .find(|b| b.owner.is_none() && b.checkout.relative_path == *path);
            let Some(fixed) = found else {
                port.vacant(&data.task, path)?;
                return Ok((Step::Fixed(path.clone()), None));
            };
            if fixed.branch != base.name {
                return Err(invalid("已建固定模板与目标分支不符"));
            }
            Some(&fixed.checkout)
        }
    };
    let template = if let Some(checkout) = checkout {
        let f = port.history(checkout, None, 1)?;
        if !f.status.changes.is_empty()
            || f.status.operation.is_some()
            || f.head != Head::Branch(base.name.clone())
            || f.oid.as_ref() != Some(&base.oid)
        {
            return Err(invalid(
                "模板分支已变化、存在本地修改或未完成操作，请保留现场",
            ));
        }
        Some(Fingerprint::of(&f)?)
    } else {
        None
    };
    let Some(method) = base.method else {
        return Ok((Step::Create, template));
    };
    if let Some(reference) = h
        .refs
        .iter()
        .find(|r| r.name == format!("refs/heads/{}", base.upstream))
        .and_then(|r| r.upstream.as_deref())
        .and_then(|u| u.strip_prefix("refs/remotes/"))
    {
        let (remote, branch) = reference
            .split_once('/')
            .ok_or_else(|| invalid("远端跟踪名不可用"))?;
        if !h.remotes.iter().any(|r| r == remote) {
            return Err(invalid("跟踪远端缺失"));
        }
        let fetch = Step::Fetch(Tracking {
            remote: remote.into(),
            branch: branch.into(),
            endpoint: port.endpoint(primary, remote)?,
        });
        if !journal.completed(scope, "fetch", &Fingerprint::of(&fetch)?)? {
            return Ok((fetch, template));
        }
        let tip = h
            .refs
            .iter()
            .find(|r| r.name == format!("refs/remotes/{reference}"))
            .and_then(|r| r.commit.clone())
            .ok_or_else(|| invalid("获取后跟踪引用仍缺失"))?;
        if !port.ancestor(primary, &base.source, &tip)? {
            return Err(invalid("本地上游含独有提交，请核对基线"));
        }
        base.source = tip;
    }
    if port.ancestor(primary, &base.source, &base.oid)? {
        return Ok((Step::Create, template));
    }
    if data
        .previous
        .iter()
        .any(|r| r.step == "sync" && r.state == ResultState::Verified)
    {
        return Err(invalid("已同步的上游或模板再次变化，须重新选择基线"));
    }
    let ff = port.ancestor(primary, &base.oid, &base.source)?;
    if !ff && method == Method::FastForward {
        return Err(invalid("模板与上游分叉，快进不可用"));
    }
    match checkout {
        Some(c) => Ok((Step::Synchronize(c.clone(), method), template)),
        None if matches!(&h.head,Head::Branch(b) if b==&base.name) => {
            Err(invalid("模板正由主目录检出，请显式配置主目录模板"))
        }
        None if ff => Ok((Step::Advance, template)),
        None => Err(invalid("仅引用模板已分叉，请显式选择固定树或主目录合流")),
    }
}

/// 只能由明确点击确认的命令封装。未审批计划、预览内容和序列化数据均不可代替它。
pub struct ApprovedTree<'a>(&'a TreePlan);

impl ApprovedTree<'_> {
    /// 持锁后先查幂等记录。
    pub fn plan(&self) -> &TreePlan {
        self.0
    }
    /// 失效时无副作用，回到预览。
    pub fn recheck(&self, port: &impl TreePort) -> io::Result<Receipt> {
        let p = self.0;
        if p.created.elapsed().map_err(io::Error::other)? > Duration::from_secs(300) {
            return Err(invalid("工作树计划已过期"));
        }
        let repo = p
            .data
            .task
            .primary
            .relative_path
            .to_str()
            .ok_or_else(|| invalid("仓名无法表示"))?;
        let current = preview_scope(port, p.page.clone(), repo, p.sync, p.reopen)?;
        if p.digest != current.digest || p.data != current.data {
            return Err(invalid("仓、上游、目录、原文或配置已变，请重新预览"));
        }
        Ok(Receipt {
            operation: p.request,
            task: Fingerprint::of(&p.data.task)?,
            plan: p.digest.clone(),
            step: p.data.step.key()?,
            signature: Fingerprint::of(&p.data.step)?,
            state: ResultState::Started,
            at: SystemTime::now(),
            after: None,
        })
    }
}

/// 只消费单步。页面必须为下一步重新展示实际目标。
pub fn confirm_tree(port: &impl TreePort, plan: &TreePlan) -> io::Result<Receipt> {
    if plan.data.step == Step::Ready {
        return Err(invalid("任务树已就绪，无待执行步骤"));
    }
    port.apply_tree(ApprovedTree(plan))
}

/// 观测工作树的只读清理前检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObservedCheckoutState {
    /// 相对工作区根的路径。
    pub relative_path: PathBuf,
    /// 实际当前分支。
    pub branch: String,
    /// 当前 HEAD 提交 OID。
    pub head: Oid,
    /// 已修改或暂存文件数。
    pub dirty_count: usize,
    /// 未跟踪文件数。
    pub untracked_count: usize,
    /// 是否存在被忽略但可能包含本地材料的文件。
    pub has_ignored: bool,
    /// 是否存在未完成的 Git 操作。
    pub has_operation: bool,
    /// 是否已纳入本区受管 `Journal`。
    pub is_managed: bool,
}

/// 观测工作树认领预览（两阶段显式确认，绝不自动认领）。
#[derive(Debug, Clone)]
pub struct ClaimPlan {
    page: Arc<Page>,
    task: Task,
    checkout: CheckoutIdentity,
    location: DirectoryIdentity,
    control: DirectoryIdentity,
    branch: String,
    base: Oid,
    created: SystemTime,
    request: Uuid,
    digest: Fingerprint,
}

impl ClaimPlan {
    /// 目标需求与物理仓任务标识。
    pub fn task(&self) -> &Task {
        &self.task
    }
    /// 待认领工作树的相对路径。
    pub fn relative_path(&self) -> &Path {
        &self.checkout.relative_path
    }
    /// 待认领工作树的当前分支。
    pub fn branch(&self) -> &str {
        &self.branch
    }
    /// 待认领工作树当前的基准提交号。
    pub fn base(&self) -> &Oid {
        &self.base
    }
    /// 认领操作 ID。
    pub fn operation(&self) -> Uuid {
        self.request
    }
    /// 计划摘要。
    pub fn digest(&self) -> &Fingerprint {
        &self.digest
    }
    /// 拟写入的受管绑定（`claimed = true`）。
    pub fn binding(&self) -> Binding {
        Binding {
            owner: Some(self.task.clone()),
            checkout: self.checkout.clone(),
            location: self.location.clone(),
            control: self.control.clone(),
            branch: self.branch.clone(),
            base: self.base.clone(),
            receipt: self.request,
            claimed: true,
        }
    }
}

/// 仅限用户显式点击确认认领时构造。
pub struct ApprovedClaim<'a>(&'a ClaimPlan);

impl ApprovedClaim<'_> {
    /// 访问已核对的认领计划。
    pub fn plan(&self) -> &ClaimPlan {
        self.0
    }
    /// 锁内重检过期时间、任务状态与双向指针，返回待落盘的 `Started` 凭据。
    pub fn recheck(&self, port: &impl ClaimPort) -> io::Result<Receipt> {
        let p = self.0;
        if p.created.elapsed().map_err(io::Error::other)? > Duration::from_secs(300) {
            return Err(invalid("认领计划已过期，请重新预览"));
        }
        let repo = p
            .task
            .primary
            .relative_path
            .to_str()
            .ok_or_else(|| invalid("仓名无法表示"))?;
        let current = preview_claim_worktree(
            port,
            p.page.clone(),
            repo,
            &p.checkout.relative_path,
            &p.branch,
        )?;
        if current.digest != p.digest {
            return Err(invalid("工作树现场、需求原文或配置已变化，请重新预览"));
        }
        Ok(Receipt {
            operation: p.request,
            task: Fingerprint::of(&p.task)?,
            plan: p.digest.clone(),
            step: "create".into(),
            signature: Fingerprint::of(&("claim", &p.checkout.relative_path, &p.branch, &p.base))?,
            state: ResultState::Started,
            at: SystemTime::now(),
            after: None,
        })
    }
}

/// 观测/闲置工作树安全清理预览（仅删目录并保留分支，绝不执行 `--force`）。
#[derive(Debug, Clone)]
pub struct ObservedCleanupPlan {
    primary: CheckoutIdentity,
    state: ObservedCheckoutState,
    created: SystemTime,
    digest: Fingerprint,
    blocked_reason: Option<String>,
}

impl ObservedCleanupPlan {
    /// 目标主仓身份。
    pub fn primary(&self) -> &CheckoutIdentity {
        &self.primary
    }
    /// 预检采集的工作树现场状态。
    pub fn state(&self) -> &ObservedCheckoutState {
        &self.state
    }
    /// 是否允许执行安全移除。
    pub fn allowed(&self) -> bool {
        self.blocked_reason.is_none()
    }
    /// 若不允许移除，返回可读阻因。
    pub fn blocked_reason(&self) -> Option<&str> {
        self.blocked_reason.as_deref()
    }
    /// 计划摘要。
    pub fn digest(&self) -> &Fingerprint {
        &self.digest
    }
}

/// 仅限用户显式确认清理时构造。
pub struct ApprovedObservedCleanup<'a>(&'a ObservedCleanupPlan);

impl ApprovedObservedCleanup<'_> {
    /// 访问已预览的清理计划。
    pub fn plan(&self) -> &ObservedCleanupPlan {
        self.0
    }
    /// 锁内复核未过期且仍干净无阻因。
    pub fn recheck(&self, port: &impl ClaimPort) -> io::Result<ObservedCheckoutState> {
        let p = self.0;
        if p.created.elapsed().map_err(io::Error::other)? > Duration::from_secs(300) {
            return Err(invalid("清理预览已过期，请重新预览"));
        }
        let current = preview_observed_cleanup(
            port,
            p.primary.clone(),
            &p.state.relative_path,
            &p.state.branch,
        )?;
        if let Some(reason) = current.blocked_reason() {
            return Err(invalid(format!("已阻止清理：{reason}")));
        }
        if current.digest != p.digest {
            return Err(invalid("工作树现场已变化，请重新预览清理"));
        }
        Ok(current.state)
    }
}

/// 认领既有观测树与安全清理观测树的本地端口（独立于 `TreePort` 以避免破坏既有实现）。
pub trait ClaimPort: TreePort {
    /// 校验工作区边界、安全相对路径与双向 `.git` 指针，返回真实物理身份与 HEAD。
    fn inspect_observed(
        &self,
        primary: &CheckoutIdentity,
        relative: &Path,
        branch: &str,
    ) -> io::Result<(CheckoutIdentity, DirectoryIdentity, DirectoryIdentity, Oid)>;
    /// 锁内写入 `Verified` 的 `"create"` 收据与 `claimed: true` 的受管绑定。
    fn apply_claim(&self, command: ApprovedClaim<'_>) -> io::Result<Receipt>;
    /// 只读采集观测/受管工作树的清理前状态（脏改动、未跟踪、忽略文件与操作状态）。
    fn inspect_cleanup(
        &self,
        primary: &CheckoutIdentity,
        relative: &Path,
        branch: &str,
    ) -> io::Result<ObservedCheckoutState>;
    /// 锁内校验人工验收保护期并复核现场后执行 `git worktree remove`（保留分支，绝不 `--force`）。
    /// 本方法不检测外部活跃进程/服务/终端，仅依赖 Git 脏状态、未跟踪/忽略文件与人工保护期拦截。
    fn apply_observed_cleanup(&self, command: ApprovedObservedCleanup<'_>) -> io::Result<()>;
}

/// 预览将已存在的未纳管观测工作树显式认领入受管研发需求（不执行任何写入）。
pub fn preview_claim_worktree(
    port: &impl ClaimPort,
    page: Arc<Page>,
    repo: &str,
    relative_path: &Path,
    branch: &str,
) -> io::Result<ClaimPlan> {
    let rel_str = relative_path
        .to_str()
        .ok_or_else(|| invalid("工作树路径编码无效"))?;
    if !safe_relative(rel_str) {
        return Err(invalid("待认领工作树路径越界或不安全"));
    }
    let (task, policy) = scoped_task(port, &page, repo, false)?;
    let journal = port.journal(&task.primary)?;
    if journal.task(&task)?.is_some() {
        return Err(invalid("当前需求在此仓库已有受管工作树绑定，禁止重复认领"));
    }
    let scope = Fingerprint::of(&task)?;
    if journal
        .steps
        .iter()
        .any(|s| s.task == scope && s.state == ResultState::Started)
    {
        return Err(invalid("上次执行中断未核实，请先核对现场后再认领"));
    }
    if journal
        .bindings
        .iter()
        .any(|b| b.checkout.relative_path == relative_path || b.branch == branch)
    {
        return Err(invalid("目标工作树或分支已被其他绑定占用"));
    }
    let (checkout, location, control, base) =
        port.inspect_observed(&task.primary, relative_path, branch)?;
    let digest = Fingerprint::of(&(
        &task,
        &checkout,
        &location,
        &control,
        branch,
        &base,
        &page.version,
        policy.digest(),
        &journal,
    ))?;
    Ok(ClaimPlan {
        page,
        task,
        checkout,
        location,
        control,
        branch: branch.to_owned(),
        base,
        created: SystemTime::now(),
        request: Uuid::new_v4(),
        digest,
    })
}

/// 用户显式确认后写入认领绑定与 `"create"` 验证收据。
pub fn confirm_claim_worktree(port: &impl ClaimPort, plan: &ClaimPlan) -> io::Result<Receipt> {
    port.apply_claim(ApprovedClaim(plan))
}

/// 预览安全清理工作树（零改动优先；脏树、未跟踪、忽略材料或未完成操作均阻断）。
pub fn preview_observed_cleanup(
    port: &impl ClaimPort,
    primary: CheckoutIdentity,
    relative_path: &Path,
    branch: &str,
) -> io::Result<ObservedCleanupPlan> {
    let rel_str = relative_path
        .to_str()
        .ok_or_else(|| invalid("工作树路径编码无效"))?;
    if !safe_relative(rel_str) {
        return Err(invalid("工作树路径越界或不安全"));
    }
    let state = port.inspect_cleanup(&primary, relative_path, branch)?;
    let blocked_reason = if state.is_managed {
        Some("受管工作树请通过「交付与清理」执行受控收尾，确保写入收据与轮次记录".into())
    } else if state.has_operation {
        Some("存在未完成的 Git 操作（如合并/变基/拣选）".into())
    } else if state.dirty_count > 0 {
        Some(format!("仍有 {} 处未提交改动", state.dirty_count))
    } else if state.untracked_count > 0 {
        Some(format!("仍有 {} 个未跟踪文件", state.untracked_count))
    } else if state.has_ignored {
        Some("存在被忽略的本地材料文件，请先核实保留或备份".into())
    } else {
        None
    };
    let digest = Fingerprint::of(&(&primary, &state))?;
    Ok(ObservedCleanupPlan {
        primary,
        state,
        created: SystemTime::now(),
        digest,
        blocked_reason,
    })
}

/// 用户显式确认后执行受控目录移除并保留本地分支。
pub fn confirm_observed_cleanup(
    port: &impl ClaimPort,
    plan: &ObservedCleanupPlan,
) -> io::Result<()> {
    if let Some(reason) = plan.blocked_reason() {
        return Err(invalid(format!("拒绝清理工作树：{reason}")));
    }
    port.apply_observed_cleanup(ApprovedObservedCleanup(plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一动作被重复确认仅返回旧凭据。改参和未知状态不重放。
    #[test]
    fn replay_binds_to_arguments_and_result() -> io::Result<()> {
        let operation = Uuid::new_v4();
        let plan = Fingerprint::bytes(b"plan");
        let task = Fingerprint::bytes(b"task");
        let signature = Fingerprint::bytes(b"installer");
        let mut journal = Journal::default();
        let receipt = Receipt {
            operation,
            task: task.clone(),
            plan: plan.clone(),
            step: "install".into(),
            signature: signature.clone(),
            state: ResultState::Started,
            at: SystemTime::now(),
            after: None,
        };
        journal.steps.push(receipt);
        assert!(journal.replay(operation, &plan).is_err());
        assert!(journal.completed(&task, "install", &signature).is_err());
        journal.steps[0].state = ResultState::Failed;
        assert!(!journal.completed(&task, "install", &signature)?);
        journal.steps[0].state = ResultState::Verified;
        assert_eq!(
            journal.replay(operation, &plan)?,
            Some(journal.steps[0].clone())
        );
        assert!(journal.replay(operation, &task).is_err());
        assert!(journal.completed(&task, "install", &signature)?);
        assert!(journal.completed(&task, "install", &plan).is_err());
        assert!(!journal.completed(&plan, "install", &signature)?);
        assert!(!journal.completed(&task, "initialize", &signature)?);
        Ok(())
    }
}
