//! 在已登记工作区内预览配置。确认时重新扫描并比较整份计划，绝无 Git 写入口。

use super::{
    Catalog, Registration, Registry, WorkspaceReader, invalid, preview_workspace, read_checked,
};
use gitspace_domain::{
    CheckoutIdentity, Head, Preview, Repository, RepositoryState, WorkspaceKey,
    discovery::Layer,
    policy::{Effective, Operation, Pack, Placement, Policy},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::PathBuf, time::SystemTime};
use uuid::Uuid;

/// 此入口仅规划受限动作。变基不在桌面默认上限中，所有参数仍缺执行授权。
const LIMIT: &[Operation] = &[
    Operation::Mount,
    Operation::Sync,
    Operation::SingleGit,
    Operation::Reorder,
    Operation::Install,
    Operation::Compile,
    Operation::Check,
    Operation::Test,
    Operation::Package,
    Operation::McpRead,
    Operation::McpReply,
    Operation::McpEdit,
    Operation::Pipeline,
    Operation::Trigger,
    Operation::Service,
    Operation::Terminal,
];

/// 严格分开已生效版本、本地草稿与上一版。回退也必须重新预览。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// 当前有效值，即使草稿损坏也可查看。
    Active,
    /// 用户另存的候选差量。
    Draft,
    /// 先前的有效差量，第一次启用前为通用预设。
    Previous,
}

/// 对输入原文及稳定排序对象生成版本标识。摘要不充当权限凭证。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint(pub String);

impl Fingerprint {
    /// 草稿原始字节的变化也使旧计划失效。
    pub fn bytes(bytes: &[u8]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut value = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            value.push(HEX[usize::from(byte >> 4)] as char);
            value.push(HEX[usize::from(byte & 15)] as char);
        }
        Self(value)
    }

    /// 只接受有稳定序列化顺序的数据。路径损失或时间编码失败时禁止发布。
    pub fn of(value: &impl Serialize) -> io::Result<Self> {
        Ok(Self::bytes(
            &serde_json::to_vec(value).map_err(io::Error::other)?,
        ))
    }
}

/// 本区当前指针与预览源。不存在活动版本时使用内置通用预设。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inputs {
    /// 最新发布的操作号。
    pub version: Option<Uuid>,
    /// 全局默认策略层（来自 `global-policy.json`，缺省为空层）。
    pub global: Layer,
    /// 全局默认策略层的内容摘要（用于确认前检测全局切换）。
    pub global_revision: Option<Fingerprint>,
    /// 当前生效的差量。
    pub active: Policy,
    /// 候选差量。
    pub candidate: Policy,
    /// 候选来源版本。草稿用原始字节，历史版本用不可变内容摘要。
    pub revision: Fingerprint,
}

/// 配置持久化只接受成功复核后的命令。与登记共享写互斥。
pub trait PolicyStore: Registry {
    /// 仅从请求指定的工作区读取。
    fn inputs(&self, workspace: WorkspaceKey, source: Source) -> io::Result<Inputs>;
    /// 锁内再次确认登记和原文件版本，再原子发布独立版本。
    fn activate(&self, change: Activation<'_>) -> io::Result<()>;
}

/// 绑定真实检出位置和影响该仓的证据，计划变化与其他仓分开计算。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSnapshot {
    /// 已确认登记的工作区、物理仓和检出位置。
    pub checkout: CheckoutIdentity,
    /// 当前实际分支或游离对象。
    pub head: Head,
    /// 尚无提交的仓保持空值。
    pub oid: Option<String>,
    /// Git、工作树占用、规则、工具证据及身份的指纹。
    pub inputs: Fingerprint,
    /// 当前生效参数和来源。
    pub active: Effective,
    /// 候选参数及其来源。
    pub proposed: Effective,
    /// 本仓生效配置指纹，不含其他仓的覆写。
    pub config: Fingerprint,
}

impl PlanSnapshot {
    /// 只影响来源的变动也要展示和复核。
    pub fn changed(&self) -> bool {
        self.active != self.proposed
    }
}

/// GUI 只读计划。不得通过调用方传入修改过的字段来跳过复核。
#[derive(Debug, PartialEq, Eq)]
pub struct PolicyPlan {
    before: Catalog,
    profile: Registration,
    source: Source,
    inputs: Inputs,
    plans: Vec<PlanSnapshot>,
    digest: Fingerprint,
}

impl PolicyPlan {
    /// 每行对应一个已登记仓。
    pub fn repositories(&self) -> &[PlanSnapshot] {
        &self.plans
    }
    /// 预览类型。
    pub fn source(&self) -> Source {
        self.source
    }
    /// 本次读取的当前版本。
    pub fn version(&self) -> Option<Uuid> {
        self.inputs.version
    }
    /// 当前候选包。
    pub fn pack(&self) -> Pack {
        self.inputs.candidate.pack
    }
    /// 整份计划的内容摘要，用于核对审计。
    pub fn digest(&self) -> &Fingerprint {
        &self.digest
    }
    /// 需要重新预览的仓数。
    pub fn affected(&self) -> usize {
        self.plans.iter().filter(|p| p.changed()).count()
    }
    /// 不允许激活冲突、无变化或只读结果。
    pub fn can_apply(&self) -> bool {
        self.source != Source::Active
            && self.inputs.active != self.inputs.candidate
            && !self.plans.iter().any(|p| p.proposed.conflicted())
    }
}

/// 脱敏发布记录。无路径、命令正文、分支、客户名或审批凭据。指针可达才表示已生效。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    /// 记录格式。
    pub schema_version: u32,
    /// 操作和不可变版本的共同标识。
    pub operation: Uuid,
    /// 当前隔离域。
    pub workspace: WorkspaceKey,
    /// 登记版本。
    pub registration: Uuid,
    /// 上一有效版本。首次为空。
    pub previous: Option<Uuid>,
    /// 预览来源。
    pub source: Source,
    /// 发布时间。
    pub at: SystemTime,
    /// 生效差量摘要。
    pub config: Fingerprint,
    /// 确认时的计划摘要。
    pub plan: Fingerprint,
    /// 受影响仓数量。
    pub affected: usize,
}

/// 只能在确认后由本模块构造的单次写入请求。
pub struct Activation<'a> {
    plan: &'a PolicyPlan,
    audit: &'a Audit,
}

impl Activation<'_> {
    /// 发布前比较原切换指针。
    pub fn catalog(&self) -> &Catalog {
        &self.plan.before
    }
    /// 发布前比较本区登记文件。
    pub fn profile(&self) -> &Registration {
        &self.plan.profile
    }
    /// 发布前比较活动版本与候选文件。
    pub fn inputs(&self) -> &Inputs {
        &self.plan.inputs
    }
    /// 随差量一同持久化。
    pub fn audit(&self) -> &Audit {
        self.audit
    }
}

/// 模板路径须避开其他仓的挂载。分支占用只在同一个物理仓内比较。
fn check_occupancy(snapshot: &Preview, repo: &Repository, effective: &mut Effective, owned: bool) {
    let Some(template) = &effective.template else {
        return;
    };
    // 同名基线只派生新任务分支，不另行挂载或同步。
    if template.branch.is_some() && template.branch == template.upstream {
        return;
    }
    let fixed = match &template.placement {
        Placement::FixedTree(path) => Some(snapshot.root.path.join(path)),
        _ => None,
    };
    let matches_branch = |head: &Head| {
        matches!((head,&template.branch),
        (Head::Branch(name),Some(wanted)) if name==wanted.name())
    };
    let occupied = repo.occupied.iter().any(|tree| {
        tree.head.as_ref().is_some_and(matches_branch)
            && !(owned && fixed.as_ref() == Some(&tree.path))
    }) || fixed.as_ref().is_some_and(|path| {
        matches_branch(&repo.head)
            || snapshot
                .entries
                .iter()
                .filter_map(|entry| entry.repository())
                .any(|other| {
                    other.occupied.iter().any(|tree| {
                        !(owned && repo.common == other.common && tree.path == *path)
                            && (path.starts_with(&tree.path) || tree.path.starts_with(path))
                    })
                })
    });
    if occupied {
        effective
            .pending
            .push("Git 已登记模板路径或分支，请核对占用，禁止接管".into());
        effective.template = None;
        effective.sync = None;
    }
}

/// 既有扫描链路是唯一 Git 输入。只选取登记身份完全相符的本区对象。
pub fn preview_policy(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    before: &Catalog,
    source: Source,
) -> io::Result<PolicyPlan> {
    resolve_plan(db, reader, before, None, source, None, false)
}

/// 专供单仓 Git 操作预览与复核：仅探测目标单仓并跳过跨仓模板树占用检查。
pub fn preview_git_policy(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    before: &Catalog,
    repo: &str,
) -> io::Result<PolicyPlan> {
    let layers = [(repo.to_owned(), Layer::default())].into();
    resolve_plan(
        db,
        reader,
        before,
        None,
        Source::Active,
        Some(&layers),
        true,
    )
}

/// 已选仓才参与需求层预览。配置和真实仓证据沿用工作区求值入口，不允许在这里激活策略。
pub fn preview_scoped_policy(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    before: &Catalog,
    layers: &BTreeMap<String, Layer>,
) -> io::Result<PolicyPlan> {
    resolve_plan(
        db,
        reader,
        before,
        None,
        Source::Active,
        Some(layers),
        false,
    )
}

/// 指定目标工作区预览需求层策略（允许针对非当前激活标签页的已登记工作区运行 MCP 用例）。
pub fn preview_scoped_policy_for_workspace(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    before: &Catalog,
    target: WorkspaceKey,
    layers: &BTreeMap<String, Layer>,
) -> io::Result<PolicyPlan> {
    resolve_plan(
        db,
        reader,
        before,
        Some(target),
        Source::Active,
        Some(layers),
        false,
    )
}

/// 依据同一目标工作区身份快照比较生效值与候选值（无关工作区增删不误报漂移）。
fn resolve_plan(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    before: &Catalog,
    target: Option<WorkspaceKey>,
    source: Source,
    layers: Option<&BTreeMap<String, Layer>>,
    skip_cross_repo_templates: bool,
) -> io::Result<PolicyPlan> {
    before.validate()?;
    let key = target
        .or(before.active)
        .ok_or_else(|| invalid("请先登记工作区"))?;
    let entry = before.find(key)?;
    if !db.load()?.same_workspace_entry(before, key) {
        return Err(invalid("工作区已变化，请重新加载登记"));
    }
    let profile = read_checked(db, entry)?;
    let inputs = db.inputs(key, source)?;
    inputs.active.validate().map_err(invalid)?;
    inputs.candidate.validate().map_err(invalid)?;
    let paths = profile.paths();
    if source != Source::Active
        && inputs
            .candidate
            .repositories
            .keys()
            .any(|name| !paths.iter().any(|p| p.to_str() == Some(name)))
    {
        return Err(invalid(
            "配置指向未登记的仓，请核对 repositories 中的相对路径",
        ));
    }
    if layers.is_some_and(|selected| {
        selected
            .keys()
            .any(|name| !paths.iter().any(|p| p.to_str() == Some(name)))
    }) {
        return Err(invalid("所选仓尚未在本区登记"));
    }
    // 纯说明和无仓调查只核对登记及策略版本，不因无关仓离线阻断。
    // 局部选仓优先仅探测选中仓库；仅当实际启用 `FixedTree` 且未请求跳过跨仓检查时才回退全量扫描。
    let selected_paths = layers
        .filter(|m| !m.is_empty())
        .map(|m| m.keys().map(PathBuf::from).collect::<Vec<_>>());
    let mut is_partial_snapshot = false;
    let mut snapshot = if layers.is_some_and(BTreeMap::is_empty) {
        None
    } else if let Some(selected) = &selected_paths {
        is_partial_snapshot = true;
        Some(crate::preview_workspace_selected(
            reader,
            &entry.root.path,
            selected,
        )?)
    } else {
        Some(preview_workspace(reader, &entry.root.path)?)
    };
    if snapshot.as_ref().is_some_and(|s| s.root != entry.root) {
        return Err(invalid("工作区根身份已改变，请核对登记"));
    }
    let build_plans = |snap: Option<&Preview>,
                       check_cross: bool|
     -> io::Result<Vec<PlanSnapshot>> {
        let mut plans = Vec::new();
        for checkout in &profile.repositories {
            let name = checkout
                .relative_path
                .to_str()
                .ok_or_else(|| invalid("仓库相对路径不能无损表示"))?;
            let patch = layers.and_then(|selected| selected.get(name));
            if layers.is_some() && patch.is_none() {
                continue;
            }
            let snapshot = snap.ok_or_else(|| invalid("仓库快照缺失"))?;
            let repo = snapshot
                .entries
                .iter()
                .find(|e| e.relative_path == checkout.relative_path)
                .and_then(|e| e.repository())
                .filter(|r| r.common == checkout.repo.common && r.git_dir == checkout.git_dir)
                .ok_or_else(|| invalid(format!("{name} 已离线、被排除或仓身份变化，请核对登记")))?;
            let resolve = |policy: &Policy, layer: Option<&Layer>| -> io::Result<Effective> {
                let mut result = policy
                    .resolve_with_global(Some(&inputs.global), name, layer, &repo.evidence, LIMIT)
                    .map_err(invalid)?;
                if check_cross {
                    let owned = match result.template.as_ref() {
                        Some(t)
                            if matches!(t.placement, Placement::FixedTree(_))
                                && t.branch.is_some() =>
                        {
                            if let (Placement::FixedTree(path), Some(branch)) =
                                (&t.placement, &t.branch)
                            {
                                reader.owns_template(checkout, path, branch.name())?
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    check_occupancy(snapshot, repo, &mut result, owned);
                }
                Ok(result)
            };
            let active = resolve(&inputs.active, None)?;
            let proposed = if inputs.active == inputs.candidate && patch.is_none() {
                active.clone()
            } else {
                resolve(&inputs.candidate, patch)?
            };
            plans.push(PlanSnapshot {
                checkout: checkout.clone(),
                head: repo.head.clone(),
                oid: repo.oid.clone(),
                inputs: Fingerprint::of(&(checkout, repo))?,
                config: Fingerprint::of(&proposed)?,
                active,
                proposed,
            });
        }
        Ok(plans)
    };
    let mut plans = build_plans(
        snapshot.as_ref(),
        !skip_cross_repo_templates && !is_partial_snapshot,
    )?;
    if !skip_cross_repo_templates && is_partial_snapshot {
        let uses_fixed_tree = plans.iter().any(|p| {
            [&p.active, &p.proposed].iter().any(|eff| {
                eff.template.as_ref().is_some_and(|t| {
                    matches!(t.placement, Placement::FixedTree(_))
                        && !(t.branch.is_some() && t.branch == t.upstream)
                })
            })
        });
        if uses_fixed_tree {
            let full = preview_workspace(reader, &entry.root.path)?;
            if full.root != entry.root {
                return Err(invalid("工作区根身份已改变，请核对登记"));
            }
            snapshot = Some(full);
            plans = build_plans(snapshot.as_ref(), true)?;
        }
    }
    // 同一路径不能分配给两个仓。跨仓冲突只标记涉及的仓，保留其他预览。
    if !skip_cross_repo_templates && let Some(snapshot) = &snapshot {
        check_destinations(snapshot, &mut plans)?;
    }
    let hashes = plans
        .iter()
        .map(|p| (&p.inputs, &p.config))
        .collect::<Vec<_>>();
    let digest = Fingerprint::of(&(
        entry,
        source,
        inputs.version,
        &inputs.global_revision,
        &inputs.revision,
        &inputs.candidate,
        hashes,
    ))?;
    Ok(PolicyPlan {
        before: before.clone(),
        profile,
        source,
        inputs,
        plans,
        digest,
    })
}

/// 固定树不可嵌套、重名或侵入其他直属仓。当前值与候选使用相同的边界检查。
fn check_destinations(snapshot: &Preview, plans: &mut [PlanSnapshot]) -> io::Result<()> {
    for candidate in [false, true] {
        let mut paths = std::collections::BTreeMap::<PathBuf, Vec<usize>>::new();
        for (i, row) in plans.iter().enumerate() {
            let policy = if candidate {
                &row.proposed
            } else {
                &row.active
            };
            if let Some(template) = &policy.template
                && let Placement::FixedTree(path) = &template.placement
            {
                paths.entry(path.clone()).or_default().push(i);
            }
        }
        for (path, indices) in &paths {
            let shared = indices.len() > 1
                || paths.keys().any(|other| {
                    path != other && (other.starts_with(path) || path.starts_with(other))
                });
            let collision = snapshot.entries.iter().any(|entry| {
                !entry.is_root()
                    && path.starts_with(&entry.relative_path)
                    && (!matches!(entry.state, RepositoryState::Directory)
                        || path == &entry.relative_path)
            });
            if shared || collision {
                for &i in indices {
                    let row = &mut plans[i];
                    let policy = if candidate {
                        &mut row.proposed
                    } else {
                        &mut row.active
                    };
                    policy
                        .fields
                        .entry("template.path".into())
                        .or_default()
                        .conflict = Some("路径与已有目录或其他挂载重叠，请分配独立位置".into());
                    policy.template = None;
                    policy.sync = None;
                    if candidate {
                        row.config = Fingerprint::of(&row.proposed)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// 确认时重取全部输入。任何漂移均作废，不重放旧计划或覆盖草稿。
pub fn confirm_policy(
    db: &impl PolicyStore,
    reader: &impl WorkspaceReader,
    plan: PolicyPlan,
) -> io::Result<Audit> {
    if !plan.can_apply() {
        return Err(invalid("存在冲突、无变化或仅供查看，未启用配置"));
    }
    if preview_policy(db, reader, &plan.before, plan.source)? != plan {
        return Err(invalid("配置、工作区或 Git 证据已变化，请重新预览"));
    }
    let audit = Audit {
        schema_version: 1,
        operation: Uuid::new_v4(),
        workspace: plan.profile.workspace.key,
        registration: plan.profile.workspace.version,
        previous: plan.inputs.version,
        source: plan.source,
        at: SystemTime::now(),
        config: Fingerprint::of(&plan.inputs.candidate)?,
        plan: plan.digest.clone(),
        affected: plan.affected(),
    };
    db.activate(Activation {
        plan: &plan,
        audit: &audit,
    })?;
    Ok(audit)
}
