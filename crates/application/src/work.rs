//! 首页和后续命令共用的立项、调查结案与单区草稿契约。预览不发布主记录。

use crate::{
    Catalog, WorkspaceReader,
    documents::{DocumentStore, Library, Page, SaveError, WritePlan},
    invalid,
    policy::{Fingerprint, PolicyPlan, PolicyStore, Source, preview_scoped_policy_for_workspace},
};
use gitspace_domain::{
    CheckoutIdentity, WorkspaceKey,
    discovery::{Evidence, Layer},
    documents::{Assignment, Closure, Draft, Kind, Project, ProjectApproval, Workflow},
    trees::{SlugStyle, resolve_slug, slug_policy},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
    time::SystemTime,
};
use uuid::Uuid;

/// 必须区分无原文、待立项原文与明确的结案行为，不能通过空仓列表猜测。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// 由原始诉求生成主记录。
    Create,
    /// 采用本区已有的未立项文档。
    Adopt,
    /// 完成只读调查。
    Conclude,
    /// 仅来自研发交付门禁，不能作为立项草稿。
    Advance,
}

/// 草案来源标识，用于显式区分人工创建与外部 MCP/AI 提交的待审计划。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalSource {
    /// 用户在桌面端直接编写的本地草稿。
    #[default]
    Human,
    /// 外部 AI/客户端通过 `requirement_plan_draft` 提交的待审草案（绝不自批）。
    ExternalMcp,
}

impl ProposalSource {
    /// 面向界面展示的中文来源标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Human => "本地草稿",
            Self::ExternalMcp => "外部 AI 草案",
        }
    }
}

pub mod overview;

impl Action {
    /// 同一名称用于确认窗口和审计说明。
    pub fn label(self) -> &'static str {
        match self {
            Self::Create | Self::Adopt => "立项",
            Self::Conclude => "调查结案",
            Self::Advance => "研发流转",
        }
    }
}

/// 保留输入框原文，差量 JSON 尚未写完也允许先保存草稿。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    /// 勾选时的完整检出身份摘要，路径复用时拒绝自动重绑。
    pub checkout: Fingerprint,
    /// 分工。
    pub item: String,
    /// 仅本需求的配置差量。
    pub overrides: String,
}

impl TaskInput {
    /// 依据登记身份开始填写单仓分工。
    pub fn for_checkout(checkout: &CheckoutIdentity) -> io::Result<Self> {
        Ok(Self {
            checkout: Fingerprint::of(checkout)?,
            item: String::new(),
            overrides: String::new(),
        })
    }
}

/// 草稿只驻留在已登记工作区的用户数据目录，ID 在提交立项前可编辑。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// 与业务编号无关的草稿标识。
    pub token: Uuid,
    /// 所属工作区。
    pub workspace: WorkspaceKey,
    /// 本次明确的操作。
    pub action: Action,
    /// 现有主记录的原文字节版本。
    pub base: Option<Fingerprint>,
    /// 业务编号。
    pub id: String,
    /// 文档标题。
    pub title: String,
    /// 可选简短概述（用于目录、工作树与分支名）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub slug: String,
    /// 业务标签列表（写入 YAML `tags`，便于后续搜索与同类需求关联）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 原始诉求，用户无需手工创建标题或 YAML。
    pub body: String,
    /// 工作流。
    pub workflow: Workflow,
    /// 本区相对仓路径到分工。
    pub tasks: BTreeMap<String, TaskInput>,
    /// 调查结论。
    pub conclusion: String,
    /// 结论证据。
    pub evidence: String,
    /// 明确的未核实事项。
    pub remaining: String,
    /// 草案来源（旧 JSON 缺省为 `human`）。
    #[serde(default)]
    pub source: ProposalSource,
    /// 计划依据说明（可选，供人工核对）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    /// 明确标注的待核实不确定项（可选）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertainties: Vec<String>,
}

impl Proposal {
    /// 新需求零预选，禁止擅自纳入全部登记仓。
    pub fn new(workspace: WorkspaceKey) -> Self {
        Self {
            token: Uuid::new_v4(),
            workspace,
            action: Action::Create,
            base: None,
            id: Draft::suggested_id(),
            title: String::new(),
            slug: String::new(),
            tags: Vec::new(),
            body: String::new(),
            workflow: Workflow::default(),
            tasks: BTreeMap::new(),
            conclusion: String::new(),
            evidence: String::new(),
            remaining: String::new(),
            source: ProposalSource::Human,
            rationale: String::new(),
            uncertainties: Vec::new(),
        }
    }

    /// 现有原文只做绑定，不在草稿内复制正文或用旧版覆盖它。
    pub fn from_page(page: &Page) -> io::Result<Self> {
        let doc = &page.document;
        if doc.kind != Kind::Requirement {
            return Err(invalid("知识文档不可立项"));
        }
        let mut draft = Self::new(doc.key.workspace);
        draft.id = doc.key.id.clone();
        draft.title = doc.title.clone();
        draft.slug = doc.slug.clone().unwrap_or_default();
        draft.tags = doc.tags.clone();
        draft.base = Some(page.version.clone());
        if let Some(work) = &doc.project {
            if work.workflow != Workflow::Investigation
                || work.closure.is_some()
                || !matches!(doc.state.as_deref(), Some("new" | "active"))
            {
                return Err(invalid("当前需求不可按只读流程结案"));
            }
            draft.workflow = work.workflow;
            draft.action = Action::Conclude;
        } else {
            if !matches!(doc.state.as_deref(), Some("new" | "active" | "review"))
                || doc.round != Some(1)
            {
                return Err(invalid("只能采用未立项的初始需求文档（非已完成且第 1 轮）"));
            }
            draft.action = Action::Adopt;
        }
        Ok(draft)
    }

    /// 按当前工作区与打开版确定写入对象。立项不得覆盖同 ID 的其他文档。
    fn original(&self, library: &Library) -> io::Result<Option<Arc<Page>>> {
        if self.workspace != library.workspace {
            return Err(invalid("草稿与当前工作区不符"));
        }
        let page = library.pages.get(&self.id);
        if self.action == Action::Create {
            if self.base.is_some() || page.is_some() {
                return Err(invalid("文档 ID 已占用或草稿类型不符"));
            }
            return Ok(None);
        }
        let page = page.ok_or_else(|| invalid("原文已移动、删除或无法唯一定位"))?;
        if Some(&page.version) != self.base.as_ref() || Self::from_page(page)?.action != self.action
        {
            return Err(invalid("原文或流程已变化，保留草稿，请重新核对当前版本"));
        }
        Ok(Some(page.clone()))
    }

    /// 将非空差量解释为第四层，保留显式清空、禁用和恢复继承。
    fn project(&self, operation: Uuid, approval: ProjectApproval) -> io::Result<Project> {
        let mut repositories = vec![];
        for (repo, task) in &self.tasks {
            let overrides = if task.overrides.trim().is_empty() {
                Layer::new()
            } else {
                serde_json::from_str(&task.overrides).map_err(|e| {
                    invalid(format!(
                        "{repo} 的需求差量格式有误 · 第 {} 行 {} 列",
                        e.line(),
                        e.column()
                    ))
                })?
            };
            repositories.push(Assignment {
                repo: repo.clone(),
                item: task.item.trim().into(),
                checkout: task.checkout.0.clone(),
                overrides,
            });
        }
        let work = Project {
            opened_by: operation,
            workflow: self.workflow,
            repositories,
            closure: None,
            approval: Some(approval),
            delivery: None,
            history: vec![],
        };
        work.validate().map_err(invalid)?;
        Ok(work)
    }
}

/// 只恢复同一需求轮次或本区的独立草稿。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Focus {
    /// 需求 ID 及当前轮次。
    Page(String, u64),
    /// 草稿独立 ID。
    Draft(Uuid),
}

/// 可丢弃的浏览位置和不可静默覆盖的编辑草稿共用一个条件版本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notebook {
    /// 数据版本。
    pub schema_version: u32,
    /// 本区唯一身份。
    pub workspace: WorkspaceKey,
    /// 最近一次保存的版本。
    pub revision: Option<Uuid>,
    /// 上次选择的对象。
    pub selected: Option<Focus>,
    /// 独立草稿。
    pub drafts: BTreeMap<Uuid, Proposal>,
}

impl Notebook {
    /// 首次进入首页不创建空偏好文件。
    pub fn empty(workspace: WorkspaceKey) -> Self {
        Self {
            schema_version: 1,
            workspace,
            revision: None,
            selected: None,
            drafts: BTreeMap::new(),
        }
    }

    /// 任一跨区条目都会使整个文件失去写入资格。
    pub fn check(&self, workspace: WorkspaceKey) -> io::Result<()> {
        if self.schema_version != 1
            || self.workspace != workspace
            || self
                .drafts
                .iter()
                .any(|(key, d)| key != &d.token || d.workspace != workspace)
            || matches!(self.selected,Some(Focus::Draft(key)) if !self.drafts.contains_key(&key))
        {
            return Err(invalid("草稿文件版本、归属或当前选择异常，已保留原文件"));
        }
        Ok(())
    }

    /// 只覆盖同一份草稿，并定位回它。
    pub fn keep(&mut self, draft: Proposal) {
        self.selected = Some(Focus::Draft(draft.token));
        self.drafts.insert(draft.token, draft);
    }
}

/// 单次人工确认的独立记录。只含摘要和版本，无正文、仓路径、分支或审批凭据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// 格式版本。
    pub schema_version: u32,
    /// 确认操作 ID。
    pub operation: Uuid,
    /// 当前区。
    pub workspace: WorkspaceKey,
    /// 确认时登记版本。
    pub registration: Uuid,
    /// 启用的策略版本。
    pub policy: Option<Uuid>,
    /// 明确的状态变化。
    pub action: Action,
    /// 本次计划摘要。
    pub plan: Fingerprint,
    /// 初始内容版本。
    pub before: Option<Fingerprint>,
    /// 核对后的原文内容版本。
    pub after: Fingerprint,
    /// 已核准的工作流字段。
    pub scope: Fingerprint,
    /// 明确的立项批准来源（旧记录缺失时为 `None`，与文档缺省值保持严格一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ProjectApproval>,
    /// 人工确认或自动立项时间。
    pub at: SystemTime,
}

impl Decision {
    /// 正文编辑不改变已确认分工，结案后变更则须重新核实证据；立项来源须与收据一致。
    pub fn matches(&self, page: &Page) -> io::Result<bool> {
        let Some(project) = &page.document.project else {
            return Ok(false);
        };
        let closed = project.closure.is_some();
        let operation = project.decision();
        let approval_ok = if matches!(self.action, Action::Create | Action::Adopt) {
            self.approval == project.approval
        } else {
            true
        };
        let scope_ok = self.scope == scope(page)?
            || month_layout_alternate_paths(page)
                .iter()
                .any(|alt| scope_for_path(page, alt).is_ok_and(|fp| self.scope == fp));
        Ok(self.schema_version == 1
            && self.workspace == page.document.key.workspace
            && self.operation == operation
            && approval_ok
            && (self.action == Action::Conclude) == closed
            && (self.action == Action::Advance) == project.delivery.is_some()
            && (!(closed || page.document.state.as_deref() == Some("done"))
                || self.after == page.version)
            && scope_ok)
    }
}

/// 按指定路径计算业务影响摘要（供原路径及按月目录整理的等价路径核验复用）。
fn scope_for_path(page: &Page, path: &std::path::Path) -> io::Result<Fingerprint> {
    let d = &page.document;
    if d.project.as_ref().is_some_and(|p| p.delivery.is_some()) {
        return Fingerprint::of(&(&d.key, path, d.round, &d.state, &d.project, &d.acceptance));
    }
    Fingerprint::of(&(&d.key, path, d.round, &d.state, &d.project))
}

/// 计算仅因 `group_by_month` 在 `YYYY/` 与 `YYYY/MM/` 之间整理目录而产生的等价路径。
fn month_layout_alternate_paths(page: &Page) -> Vec<std::path::PathBuf> {
    use std::path::{Component, PathBuf};
    let comps: Vec<&std::ffi::OsStr> = page
        .path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect();
    if comps.len() < 3 {
        return Vec::new();
    }
    let is_year = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit());
    let is_month = |s: &str| {
        s.len() == 2
            && s.bytes().all(|b| b.is_ascii_digit())
            && s.parse::<u8>().is_ok_and(|m| (1..=12).contains(&m))
    };
    let extract_id_month = |id: &str, year: &str| -> Option<String> {
        let bytes = id.as_bytes();
        if bytes.len() < 8 {
            return None;
        }
        for i in 0..=bytes.len() - 8 {
            let seg = &bytes[i..i + 8];
            if seg.iter().all(u8::is_ascii_digit)
                && std::str::from_utf8(&seg[..4]).ok() == Some(year)
                && let Ok(mm) = std::str::from_utf8(&seg[4..6])
                && is_month(mm)
                && std::str::from_utf8(&seg[6..8])
                    .ok()
                    .and_then(|d| d.parse::<u8>().ok())
                    .is_some_and(|d| (1..=31).contains(&d))
            {
                return Some(mm.to_owned());
            }
        }
        None
    };
    let mut alts = Vec::new();
    for i in 0..comps.len().saturating_sub(2) {
        let Some(year) = comps[i].to_str().filter(|s| is_year(s)) else {
            continue;
        };
        let next = comps[i + 1].to_str();
        if next.is_some_and(is_month) {
            if i + 2 < comps.len() {
                let mut p = PathBuf::new();
                for (idx, seg) in comps.iter().enumerate() {
                    if idx != i + 1 {
                        p.push(seg);
                    }
                }
                alts.push(p);
            }
        } else if let Some(mm) = extract_id_month(&page.document.key.id, year) {
            let mut p = PathBuf::new();
            for (idx, seg) in comps.iter().enumerate() {
                p.push(seg);
                if idx == i {
                    p.push(&mm);
                }
            }
            alts.push(p);
        }
    }
    alts
}

/// 有业务影响的字段均纳入审计关联。手工改 YAML 不能伪造已核准的状态。
pub(crate) fn scope(page: &Page) -> io::Result<Fingerprint> {
    scope_for_path(page, &page.path)
}

/// 在本区绑定上核实独立的决策收据。
pub trait WorkStore: DocumentStore {
    /// 旧版纯文档及失去收据的声明不解释为核准。
    fn approved(&self, page: &Page) -> io::Result<bool>;
}

/// 不可变预览。确认前再次读取登记、策略、仓和原文。
#[derive(Debug)]
pub struct WorkPlan {
    draft: Proposal,
    operation: Uuid,
    approval: ProjectApproval,
    original: Option<Arc<Page>>,
    result: Arc<Page>,
    policy: PolicyPlan,
    digest: Fingerprint,
}

impl WorkPlan {
    /// 逐仓查看工作区值与本需求实际生效值。
    pub fn policy(&self) -> &PolicyPlan {
        &self.policy
    }
    /// 拟发布的完整主记录。
    pub fn result(&self) -> &Arc<Page> {
        &self.result
    }
    /// 预览绑定的草稿。
    pub fn draft(&self) -> &Proposal {
        &self.draft
    }
    /// 暂停无法求值或试图扩权的确认。保留来源以便修改。
    pub fn allowed(&self) -> bool {
        !self
            .policy
            .repositories()
            .iter()
            .any(|r| r.proposed.conflicted())
    }
}

/// 对已批准或待立项的仓使用统一第四层，路径相同也必须核实实际 checkout 身份。
pub fn project_policy(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    catalog: &Catalog,
    project: &Project,
) -> io::Result<PolicyPlan> {
    let key = catalog.active.ok_or_else(|| invalid("请先登记工作区"))?;
    project_policy_for_workspace(db, reader, catalog, key, project)
}

/// 面向指定工作区校验已选仓库及需求层策略。
pub fn project_policy_for_workspace(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    catalog: &Catalog,
    key: WorkspaceKey,
    project: &Project,
) -> io::Result<PolicyPlan> {
    project.validate().map_err(invalid)?;
    let layers = project
        .repositories
        .iter()
        .map(|item| (item.repo.clone(), item.overrides.clone()))
        .collect();
    let policy = preview_scoped_policy_for_workspace(db, reader, catalog, key, &layers)?;
    for item in &project.repositories {
        let row = policy
            .repositories()
            .iter()
            .find(|r| r.checkout.relative_path.to_str() == Some(&item.repo))
            .ok_or_else(|| invalid("分工仓不在本区登记内"))?;
        if item.checkout != Fingerprint::of(&row.checkout)?.0 {
            return Err(invalid(format!(
                "{} 的检出身份已改变，请核对登记，禁止按同名仓重绑",
                item.repo
            )));
        }
    }
    Ok(policy)
}

/// 构造人工立项计划不落盘。确认时使用原操作号再求值，避免因随机 ID 导致预览失效。
pub fn prepare_work(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    draft: Proposal,
) -> io::Result<WorkPlan> {
    prepare_work_with_approval(
        db,
        reader,
        store,
        catalog,
        library,
        draft,
        ProjectApproval::Human,
    )
}

/// GUI 与 MCP 共用的唯一需求与草案统计口径（附着草案不重复计入总数；忽略已立项需求上的陈旧 `Adopt`）。
pub fn count_requirements(
    pages: &BTreeMap<String, Arc<Page>>,
    drafts: &BTreeMap<Uuid, Proposal>,
    wt_counts: &BTreeMap<String, usize>,
    worktree_only_ids: &BTreeSet<String>,
) -> gitspace_domain::documents::RequirementCounts {
    let mut counts = gitspace_domain::documents::RequirementCounts::default();
    let mut pending_adopt_ids = BTreeSet::new();
    for draft in drafts.values() {
        if matches!(draft.action, Action::Adopt | Action::Conclude)
            && let Some(page) = pages.get(&draft.id)
            && page.document.kind == Kind::Requirement
        {
            if draft.action == Action::Adopt && page.document.project.is_some() {
                continue;
            }
            counts.attached_plan_drafts += 1;
            if draft.action == Action::Adopt {
                pending_adopt_ids.insert(draft.id.clone());
            }
        } else {
            counts.standalone_drafts += 1;
        }
    }
    let mut seen_req_ids = BTreeSet::new();
    for (id, page) in pages {
        if page.document.kind != Kind::Requirement {
            continue;
        }
        seen_req_ids.insert(id.clone());
        let is_managed = page.document.project.is_some();
        let state = page.document.state.as_deref().unwrap_or("new");
        let has_pending_draft = !is_managed && pending_adopt_ids.contains(id);
        let wt_count = wt_counts.get(id).copied().unwrap_or(0);
        counts.record_requirement(is_managed, state, has_pending_draft, wt_count);
    }
    counts.worktree_only = worktree_only_ids
        .iter()
        .filter(|id| !seen_req_ids.contains(*id))
        .count();
    counts
}

/// 按指定立项来源构造计划；若为 `AutoPolicy`，立即核验策略允许且拒绝结案/流转动作。
pub fn prepare_work_with_approval(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    draft: Proposal,
    approval: ProjectApproval,
) -> io::Result<WorkPlan> {
    prepare(
        db,
        reader,
        store,
        catalog,
        library,
        draft,
        Uuid::new_v4(),
        approval,
    )
}

/// 处理已有文档和新文件共用同样的条件保存前置检查。
#[allow(clippy::too_many_arguments)]
fn prepare(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    draft: Proposal,
    operation: Uuid,
    approval: ProjectApproval,
) -> io::Result<WorkPlan> {
    let key = store.workspace();
    if draft.action == Action::Advance
        || draft.workspace != key
        || catalog.find(key).is_err()
        || !db.load()?.same_workspace_entry(catalog, key)
        || !library.issues.is_empty()
    {
        return Err(invalid("工作区不符或文档待核对，请先在文档页处理"));
    }
    if approval == ProjectApproval::AutoPolicy {
        if !matches!(draft.action, Action::Create | Action::Adopt) {
            return Err(invalid("只读结案与交付流转仅允许人工确认"));
        }
        let inputs = db.inputs(key, Source::Active)?;
        let (require_manual, origin) = inputs
            .active
            .effective_manual_project_approval(Some(&inputs.global))
            .map_err(invalid)?;
        if require_manual {
            return Err(invalid(format!(
                "当前生效策略（来源：{origin}）要求人工确认立项，禁止自动立项"
            )));
        }
    }
    let layout = store.layout();
    let original = draft.original(library)?;
    let (path, raw) = if draft.action == Action::Conclude {
        let page = original.as_ref().ok_or_else(|| invalid("缺少调查原文"))?;
        let work = page
            .document
            .project
            .as_ref()
            .ok_or_else(|| invalid("未立项"))?;
        if !store.approved(page)? {
            return Err(invalid("声明与立项证据不符，禁止结案"));
        }
        let closure = Closure {
            operation,
            conclusion: draft.conclusion.trim().into(),
            evidence: draft.evidence.trim().into(),
            remaining: draft.remaining.trim().into(),
        };
        (
            page.path.clone(),
            work.conclude(
                &page.raw,
                layout,
                page.document.state.as_deref().unwrap_or_default(),
                &closure,
            )
            .map_err(invalid)?,
        )
    } else {
        let project = draft.project(operation, approval)?;
        let (path, raw) = if let Some(page) = &original {
            (page.path.clone(), page.raw.to_string())
        } else {
            if draft.body.trim().is_empty() {
                return Err(invalid("请填写原始诉求"));
            }
            let inputs = db.inputs(key, Source::Active)?;
            let effective = inputs
                .active
                .resolve_with_global(Some(&inputs.global), ".", None, &Evidence::default(), &[])
                .map_err(invalid)?;
            let (style, max_chars) = slug_policy(&effective).map_err(invalid)?;
            let explicit = (!draft.slug.trim().is_empty()).then_some(draft.slug.trim());
            let resolved_slug = if style != SlugStyle::DocSlug || explicit.is_some() {
                Some(
                    resolve_slug(explicit, None, Some(&draft.title), style, max_chars)
                        .map_err(invalid)?,
                )
            } else {
                None
            };
            Draft {
                id: draft.id.clone(),
                kind: Kind::Requirement,
                title: draft.title.clone(),
                slug: resolved_slug,
                tags: gitspace_domain::documents::normalize_tags(draft.tags.iter().cloned()),
                body: format!("# {}\n\n{}\n", draft.title.trim(), draft.body.trim_end()),
            }
            .render_at(key, layout, store.year(), Some(store.month()))
            .map_err(invalid)?
        };
        (path, project.initiate(&raw, layout).map_err(invalid)?)
    };
    let result = Arc::new(Page::parse(key, layout, path, raw.into()).map_err(invalid)?);
    let project = result
        .document
        .project
        .as_ref()
        .ok_or_else(|| invalid("未形成有效需求"))?;
    let policy = project_policy_for_workspace(db, reader, catalog, key, project)?;
    let digest = Fingerprint::of(&(
        operation,
        &draft,
        approval,
        policy.digest(),
        &result.version,
        &result.path,
    ))?;
    Ok(WorkPlan {
        draft,
        operation,
        approval,
        original,
        result,
        policy,
        digest,
    })
}

/// 单次人工确认消费整份计划。版本、仓或规则变化必须重新预览，绝不执行 Git 写入。
pub fn confirm_work(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    plan: WorkPlan,
) -> Result<Arc<Page>, SaveError> {
    confirm_work_with_approval(
        db,
        reader,
        store,
        catalog,
        library,
        plan,
        ProjectApproval::Human,
    )
}

/// 按指定立项来源确认消费整份计划；再次核验策略（含全局层）与摘要，绝不伪造人工确认。
pub fn confirm_work_with_approval(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    plan: WorkPlan,
    approval: ProjectApproval,
) -> Result<Arc<Page>, SaveError> {
    if !plan.allowed() {
        return Err(invalid("配置冲突，已停止提交主记录").into());
    }
    if plan.approval != approval {
        return Err(invalid("立项来源与预览计划不符，已停止提交").into());
    }
    let current = prepare(
        db,
        reader,
        store,
        catalog,
        library,
        plan.draft.clone(),
        plan.operation,
        approval,
    )?;
    if current.digest != plan.digest || current.policy != plan.policy {
        return Err(invalid("登记、策略、原文或 Git 证据发生变化，请重新预览").into());
    }
    let decision = Decision {
        schema_version: 1,
        operation: current.operation,
        workspace: store.workspace(),
        registration: catalog.find(store.workspace())?.version,
        policy: current.policy.version(),
        action: current.draft.action,
        plan: current.digest,
        before: current.original.as_ref().map(|p| p.version.clone()),
        after: current.result.version.clone(),
        scope: scope(&current.result)?,
        approval: if matches!(current.draft.action, Action::Create | Action::Adopt) {
            Some(approval)
        } else {
            None
        },
        at: SystemTime::now(),
    };
    store.publish_document(WritePlan {
        before: current.original,
        after: current.result.clone(),
        decision: Some(decision),
    })?;
    Ok(current.result)
}

/// 向已立项受管研发需求追加分工仓的不可变预览计划。
#[derive(Debug)]
pub struct AppendReposPlan {
    req_id: String,
    added: Vec<Assignment>,
    operation: Uuid,
    approval: ProjectApproval,
    original: Arc<Page>,
    result: Arc<Page>,
    policy: PolicyPlan,
    digest: Fingerprint,
}

impl AppendReposPlan {
    /// 逐仓查看追加后全部责任仓的生效策略。
    pub fn policy(&self) -> &PolicyPlan {
        &self.policy
    }
    /// 拟发布的完整主记录。
    pub fn result(&self) -> &Arc<Page> {
        &self.result
    }
    /// 本次拟追加的分工仓清单。
    pub fn added(&self) -> &[Assignment] {
        &self.added
    }
    /// 若任一责任仓存在策略冲突则暂停确认。
    pub fn allowed(&self) -> bool {
        !self
            .policy
            .repositories()
            .iter()
            .any(|r| r.proposed.conflicted())
    }
}

/// 构造向已立项受管研发需求追加分工仓的预览计划（不落盘）。
#[allow(clippy::too_many_arguments)]
pub fn prepare_append_repositories(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    req_id: &str,
    added: Vec<Assignment>,
    approval: ProjectApproval,
) -> io::Result<AppendReposPlan> {
    prepare_append_inner(
        db,
        reader,
        store,
        catalog,
        library,
        req_id,
        added,
        Uuid::new_v4(),
        approval,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_append_inner(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    req_id: &str,
    added: Vec<Assignment>,
    operation: Uuid,
    approval: ProjectApproval,
) -> io::Result<AppendReposPlan> {
    let key = store.workspace();
    if catalog.find(key).is_err()
        || !db.load()?.same_workspace_entry(catalog, key)
        || !library.issues.is_empty()
    {
        return Err(invalid("工作区不符或文档待核对，请先在文档页处理"));
    }
    if approval == ProjectApproval::AutoPolicy {
        let inputs = db.inputs(key, Source::Active)?;
        let (require_manual, origin) = inputs
            .active
            .effective_manual_project_approval(Some(&inputs.global))
            .map_err(invalid)?;
        if require_manual {
            return Err(invalid(format!(
                "当前生效策略（来源：{origin}）要求人工确认立项变更，禁止自动追加分工仓"
            )));
        }
    }
    let page = library
        .pages
        .get(req_id)
        .filter(|p| p.document.kind == Kind::Requirement)
        .cloned()
        .ok_or_else(|| invalid(format!("未找到需求：{req_id}")))?;
    let project = page
        .document
        .project
        .as_ref()
        .ok_or_else(|| invalid("目标需求尚未正式立项，请先立项或提交立项草案"))?;
    if !store.approved(&page)? {
        return Err(invalid("需求立项收据核验不通过，禁止追加分工仓"));
    }
    let layout = store.layout();
    let state = page.document.state.as_deref().unwrap_or("new");
    let raw = project
        .append_repositories(&page.raw, layout, state, &added, operation, approval)
        .map_err(invalid)?;
    let result =
        Arc::new(Page::parse(key, layout, page.path.clone(), raw.into()).map_err(invalid)?);
    let next_project = result
        .document
        .project
        .as_ref()
        .ok_or_else(|| invalid("追加后缺少有效立项结构"))?;
    let policy = project_policy_for_workspace(db, reader, catalog, key, next_project)?;
    let digest = Fingerprint::of(&(
        "append_repositories",
        operation,
        req_id,
        &added,
        approval,
        policy.digest(),
        &result.version,
        &result.path,
    ))?;
    Ok(AppendReposPlan {
        req_id: req_id.to_owned(),
        added,
        operation,
        approval,
        original: page,
        result,
        policy,
        digest,
    })
}

/// 消费预览计划并原子写入追加分工仓后的主记录与独立决策收据（人工或受控自动策略）。
pub fn confirm_append_repositories(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    store: &impl WorkStore,
    catalog: &Catalog,
    library: &Library,
    plan: AppendReposPlan,
    approval: ProjectApproval,
) -> Result<Arc<Page>, SaveError> {
    if !plan.allowed() {
        return Err(invalid("配置冲突，已停止追加分工仓").into());
    }
    if plan.approval != approval {
        return Err(invalid("批准来源与预览计划不符，已停止追加分工仓").into());
    }
    let current = prepare_append_inner(
        db,
        reader,
        store,
        catalog,
        library,
        &plan.req_id,
        plan.added.clone(),
        plan.operation,
        approval,
    )?;
    if current.digest != plan.digest || current.policy != plan.policy {
        return Err(invalid("登记、策略、原文或 Git 证据发生变化，请重新预览").into());
    }
    let action = if current
        .result
        .document
        .project
        .as_ref()
        .is_some_and(|p| p.delivery.is_some())
    {
        Action::Advance
    } else {
        Action::Adopt
    };
    let decision = Decision {
        schema_version: 1,
        operation: current.operation,
        workspace: store.workspace(),
        registration: catalog.find(store.workspace())?.version,
        policy: current.policy.version(),
        action,
        plan: current.digest,
        before: Some(current.original.version.clone()),
        after: current.result.version.clone(),
        scope: scope(&current.result)?,
        approval: Some(approval),
        at: SystemTime::now(),
    };
    store.publish_document(WritePlan {
        before: Some(current.original),
        after: current.result.clone(),
        decision: Some(decision),
    })?;
    Ok(current.result)
}

#[cfg(test)]
mod compat_tests {
    use super::*;

    #[test]
    fn proposal_without_source_fields_deserializes_to_human_default() {
        let token = Uuid::new_v4();
        let ws = WorkspaceKey(Uuid::new_v4());
        let raw = serde_json::json!({
            "token": token,
            "workspace": ws,
            "action": "adopt",
            "base": null,
            "id": "REQ-20261222-001",
            "title": "兼容旧草稿",
            "body": "正文",
            "workflow": "development",
            "tasks": {},
            "conclusion": "",
            "evidence": "",
            "remaining": ""
        });
        let parsed: Proposal = match serde_json::from_value(raw) {
            Ok(p) => p,
            Err(e) => panic!("旧版 Proposal 反序列化失败: {e}"),
        };
        assert_eq!(parsed.source, ProposalSource::Human);
        assert!(parsed.rationale.is_empty());
        assert!(parsed.uncertainties.is_empty());
    }

    #[test]
    fn decision_matches_checks_approval_provenance() -> io::Result<()> {
        let ws = WorkspaceKey(Uuid::new_v4());
        let op = Uuid::new_v4();
        let layout = gitspace_domain::documents::Layout::default();
        let (path, raw) = Draft {
            id: "REQ-20261225-010".into(),
            kind: Kind::Requirement,
            title: "收据核验".into(),
            slug: None,
            tags: vec![],
            body: "# 收据核验\n".into(),
        }
        .render(ws, &layout, 2026)
        .map_err(invalid)?;
        let project = Project {
            opened_by: op,
            workflow: Workflow::Development,
            repositories: vec![Assignment {
                repo: ".".into(),
                checkout: "c".repeat(64),
                item: "实现".into(),
                overrides: Layer::new(),
            }],
            closure: None,
            approval: Some(ProjectApproval::AutoPolicy),
            delivery: None,
            history: vec![],
        };
        let initiated = project.initiate(&raw, &layout).map_err(invalid)?;
        let page = Page::parse(ws, &layout, path, initiated.into()).map_err(invalid)?;
        let mut decision = Decision {
            schema_version: 1,
            operation: op,
            workspace: ws,
            registration: Uuid::new_v4(),
            policy: None,
            action: Action::Adopt,
            plan: Fingerprint::bytes(b"plan"),
            before: None,
            after: page.version.clone(),
            scope: scope(&page)?,
            approval: Some(ProjectApproval::AutoPolicy),
            at: SystemTime::now(),
        };
        assert!(decision.matches(&page)?);
        decision.approval = Some(ProjectApproval::Human);
        assert!(!decision.matches(&page)?);
        Ok(())
    }

    #[test]
    fn decision_matches_allows_month_folder_reorganization_only() -> io::Result<()> {
        let ws = WorkspaceKey(Uuid::new_v4());
        let op = Uuid::new_v4();
        let layout = gitspace_domain::documents::Layout::default();
        let (_, raw) = Draft {
            id: "REQ-20261225-001".into(),
            kind: Kind::Requirement,
            title: "按月整理兼容性".into(),
            slug: Some("demo".into()),
            tags: vec![],
            body: "# 按月整理兼容性\n".into(),
        }
        .render(ws, &layout, 2026)
        .map_err(invalid)?;
        let project = Project {
            opened_by: op,
            workflow: Workflow::Development,
            repositories: vec![Assignment {
                repo: "app".into(),
                checkout: "a".repeat(64),
                item: "实现".into(),
                overrides: Layer::new(),
            }],
            closure: None,
            approval: None,
            delivery: None,
            history: vec![],
        };
        let initiated = project.initiate(&raw, &layout).map_err(invalid)?;
        let (_, raw_other) = Draft {
            id: "REQ-20261225-001".into(),
            kind: Kind::Requirement,
            title: "按月整理兼容性".into(),
            slug: Some("other".into()),
            tags: vec![],
            body: "# 按月整理兼容性\n".into(),
        }
        .render(ws, &layout, 2026)
        .map_err(invalid)?;
        let initiated_other = project.initiate(&raw_other, &layout).map_err(invalid)?;
        let path_year = std::path::PathBuf::from("需求/2026/REQ-20261225-001__demo/需求.md");
        let path_month = std::path::PathBuf::from("需求/2026/12/REQ-20261225-001__demo/需求.md");
        let path_wrong = std::path::PathBuf::from("需求/2026/12/REQ-20261225-001__other/需求.md");
        let page_year = Page::parse(ws, &layout, path_year.clone(), initiated.clone().into())
            .map_err(invalid)?;
        let page_month = Page::parse(ws, &layout, path_month.clone(), initiated.clone().into())
            .map_err(invalid)?;
        let page_wrong =
            Page::parse(ws, &layout, path_wrong, initiated_other.into()).map_err(invalid)?;

        let decision_year = Decision {
            schema_version: 1,
            operation: op,
            workspace: ws,
            registration: Uuid::new_v4(),
            policy: None,
            action: Action::Adopt,
            plan: Fingerprint::bytes(b"plan"),
            before: None,
            after: page_year.version.clone(),
            scope: scope(&page_year)?,
            approval: None,
            at: SystemTime::now(),
        };
        assert!(decision_year.matches(&page_month)?);
        assert!(!decision_year.matches(&page_wrong)?);

        // 反向：在 YYYY/MM/ 下立项，移回 YYYY/ 也应兼容
        let decision_month = Decision {
            scope: scope(&page_month)?,
            ..decision_year.clone()
        };
        assert!(decision_month.matches(&page_year)?);

        // 修改 YAML 状态字段后必须拒绝
        let tampered = initiated.replace("state: new", "state: active");
        let page_tampered =
            Page::parse(ws, &layout, path_month, tampered.into()).map_err(invalid)?;
        assert!(!decision_year.matches(&page_tampered)?);
        Ok(())
    }
}
