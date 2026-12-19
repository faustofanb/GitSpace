//! 单仓事实和操作意图。对象名、引用与相对路径都要经过自己的边界检查。

use crate::{CheckoutIdentity, Head, Occupancy, policy::branch_name};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};

/// 只接受完整 SHA-1 或 SHA-256 对象标识，不接受修订表达式和全零占位。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Oid(String);
impl<'de> serde::Deserialize<'de> for Oid {
    /// 恢复日志时仍只接受完整对象，阻止注入修订表达式。
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(de)?)
            .ok_or_else(|| serde::de::Error::custom("无效 Git 对象"))
    }
}
impl Oid {
    /// 对象被作为独立参数传给 Git，拒绝选项及引用表达式。
    pub fn parse(text: &str) -> Option<Self> {
        (matches!(text.len(), 40 | 64)
            && text.bytes().all(|b| b.is_ascii_hexdigit())
            && text.bytes().any(|b| b != b'0'))
        .then(|| Self(text.to_ascii_lowercase()))
    }
    /// 完整标识供命令、复制与审计使用。
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// 缩短值仅供显示。
    pub fn short(&self) -> &str {
        &self.0[..10]
    }
}

/// 单文件相对路径只允许仓内普通组件，Git 控制目录不属于业务文件。
pub fn work_path(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|part|
        matches!(part,Component::Normal(n) if !n.as_encoded_bytes().eq_ignore_ascii_case(b".git")))
}

/// 文件对比的左右端。暂存与工作区不能相互覆盖。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Side {
    /// HEAD 到索引。
    Index,
    /// 索引到工作区。
    Working,
    /// 未跟踪文件。
    New,
    /// 未合并索引。
    Conflict,
    /// 指定父节点到提交，初始提交无父节点。
    Commit {
        /// 根提交对应空树。
        parent: Option<Oid>,
        /// 右侧完整对象名。
        oid: Oid,
    },
}

impl Side {
    /// 列标题同时标明两端来源。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Index => "已暂存",
            Self::Working => "未暂存",
            Self::New => "未跟踪",
            Self::Conflict => "冲突",
            Self::Commit { .. } => "提交差异",
        }
    }
}

/// 重命名必须保留原路径。双区同时修改以两行独立呈现。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Change {
    /// 对比范围。
    pub side: Side,
    /// Git 报告的变更类型。
    pub code: char,
    /// 当前路径。
    pub path: PathBuf,
    /// 重命名或复制之前的路径。
    pub previous: Option<PathBuf>,
}

/// 工作区状态和已配置的本地上游跟踪差距，无网络查询。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Status {
    /// 独立的变更行。
    pub changes: Vec<Change>,
    /// 当前分支的本地上游名。
    pub upstream: Option<String>,
    /// 相对已知上游的领先、落后数量。
    pub ahead_behind: Option<(u64, u64)>,
    /// 正在进行的合并、变基或其他流程。
    pub operation: Option<String>,
}

/// 引用与解引用后的提交分开，标签可能指向非提交对象。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reference {
    /// 完整引用名。
    pub name: String,
    /// 直接指向的对象。
    pub oid: Oid,
    /// 可解引用时的提交。
    pub commit: Option<Oid>,
    /// 上游引用。
    pub upstream: Option<String>,
    /// 符号引用的目标。
    pub symbolic: Option<String>,
}

impl Reference {
    /// 展示类型，不用可变名称推断业务角色。
    pub fn group(&self) -> &'static str {
        if self.name.starts_with("refs/heads/") {
            "本地"
        } else if self.name.starts_with("refs/remotes/") {
            "远端"
        } else if self.name.starts_with("refs/tags/") {
            "标签"
        } else {
            "其他"
        }
    }
    /// 保留实际的多段分支名。
    pub fn short(&self) -> &str {
        self.name.splitn(3, '/').nth(2).unwrap_or(&self.name)
    }
}

/// DAG 的每个提交保留全部父对象，支持合并提交逐父查看。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Commit {
    /// 提交对象。
    pub oid: Oid,
    /// 有序父对象。
    pub parents: Vec<Oid>,
    /// 提交主题。
    pub subject: String,
    /// 作者显示名。
    pub author: String,
    /// 带时区的作者时间。
    pub time: String,
}

/// 按原始拓扑排序推导的显示泳道。连线以半行端点为单位。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    /// 当前节点的列号。
    pub node: usize,
    /// 是否有上方连线。
    pub incoming: bool,
    /// 不经过当前节点的泳道迁移。
    pub continuing: Vec<(usize, usize)>,
    /// 父节点在下一行的列号。
    pub parents: Vec<usize>,
}

/// 维护尚未走到的父节点集合。合并时分叉，共同祖先只保留一条待接线。
pub fn lanes(commits: &[Commit]) -> Vec<Lane> {
    let mut active: Vec<&Oid> = vec![];
    let mut result = Vec::with_capacity(commits.len());
    for commit in commits {
        let node = active
            .iter()
            .position(|id| **id == commit.oid)
            .unwrap_or(active.len());
        let incoming = node < active.len();
        let old = active.clone();
        if incoming {
            active.remove(node);
        }
        let mut at = node;
        for parent in &commit.parents {
            if !active.contains(&parent) {
                // 极宽提交图改用对象号，避免每行保存无限增长的分支连线。
                if active.len() >= 64 {
                    return vec![];
                }
                active.insert(at, parent);
                at += 1
            }
        }
        let position = |id: &Oid| active.iter().position(|v| *v == id);
        result.push(Lane {
            node,
            incoming,
            continuing: old
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != node)
                .filter_map(|(i, id)| position(id).map(|p| (i, p)))
                .collect(),
            parents: commit.parents.iter().filter_map(position).collect(),
        });
    }
    result
}

/// Stash 和 Reflog 只把解析出的 OID 用于后续读取，显示名不能充当命令。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    /// 日志选择器。
    pub selector: String,
    /// 对应提交。
    pub oid: Oid,
    /// 日志主题。
    pub subject: String,
    /// 关联提交的时间。
    pub time: String,
}

/// 本区一个实际检出位置的快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct History {
    /// 已核实的检出位置。
    pub checkout: CheckoutIdentity,
    /// 当前分支或游离对象。
    pub head: Head,
    /// 已提交时的 HEAD。
    pub oid: Option<Oid>,
    /// 已配置远端名。
    pub remotes: Vec<String>,
    /// 占用其他分支的检出。
    pub occupied: Vec<Occupancy>,
    /// 本地工作区状态。
    pub status: Status,
    /// 本地可见的引用。
    pub refs: Vec<Reference>,
    /// 拓扑顺序的提交。
    pub commits: Vec<Commit>,
    /// 是否还有未展示的提交。
    pub has_more: bool,
    /// 储藏列表。
    pub stashes: Vec<LogEntry>,
    /// 当前 HEAD 引用日志。
    pub reflog: Vec<LogEntry>,
}

/// 仓内操作的影响范围与意图。实际执行还须通过独立审批和锁检查。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum GitAction {
    /// 获取远端跟踪引用。
    Fetch,
    /// 拉取并整合上游。
    Pull,
    /// 推送分支。
    Push,
    /// 从指定提交建分支。
    NewBranch,
    /// 检出已有分支。
    Switch,
    /// 删除已合并的空闲分支。
    DeleteBranch,
    /// 合并提交。
    Merge,
    /// 交互式重排历史。
    Rebase,
    /// 仅移动引用。
    ResetSoft,
    /// 移动引用并重置暂存区。
    ResetMixed,
    /// 连同工作文件一起重置。
    ResetHard,
    /// 反做提交。
    Revert,
    /// 优选提交。
    Pick,
    /// 储藏修改。
    SaveStash,
    /// 应用并保留储藏。
    ApplyStash,
    /// 应用成功后弹出。
    PopStash,
    /// 移除储藏。
    DropStash,
    /// 新建本地标签。
    CreateTag,
    /// 移除本地标签。
    DeleteTag,
}

impl GitAction {
    /// 权限配置的稳定标识，与界面名称分离。
    pub fn key(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Pull => "pull",
            Self::Push => "push",
            Self::NewBranch => "branch.create",
            Self::Switch => "branch.switch",
            Self::DeleteBranch => "branch.delete",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::ResetSoft => "reset.soft",
            Self::ResetMixed => "reset.mixed",
            Self::ResetHard => "reset.hard",
            Self::Revert => "revert",
            Self::Pick => "cherry_pick",
            Self::SaveStash => "stash.save",
            Self::ApplyStash => "stash.apply",
            Self::PopStash => "stash.pop",
            Self::DropStash => "stash.drop",
            Self::CreateTag => "tag.create",
            Self::DeleteTag => "tag.delete",
        }
    }

    /// 操作菜单从同一份动作表生成。
    pub const ALL: [Self; 19] = [
        Self::Fetch,
        Self::Pull,
        Self::Push,
        Self::NewBranch,
        Self::Switch,
        Self::DeleteBranch,
        Self::Merge,
        Self::Rebase,
        Self::ResetSoft,
        Self::ResetMixed,
        Self::ResetHard,
        Self::Revert,
        Self::Pick,
        Self::SaveStash,
        Self::ApplyStash,
        Self::PopStash,
        Self::DropStash,
        Self::CreateTag,
        Self::DeleteTag,
    ];

    /// 已约定的本地化操作名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Fetch => "Fetch",
            Self::Pull => "Pull",
            Self::Push => "Push",
            Self::NewBranch => "创建分支",
            Self::Switch => "切换分支",
            Self::DeleteBranch => "删除分支",
            Self::Merge => "合并",
            Self::Rebase => "交互式变基",
            Self::ResetSoft => "Soft Reset",
            Self::ResetMixed => "Mixed Reset",
            Self::ResetHard => "Hard Reset",
            Self::Revert => "Revert",
            Self::Pick => "Cherry-pick",
            Self::SaveStash => "储藏修改",
            Self::ApplyStash => "应用储藏",
            Self::PopStash => "弹出储藏",
            Self::DropStash => "删除储藏",
            Self::CreateTag => "创建标签",
            Self::DeleteTag => "删除标签",
        }
    }

    /// 在确认前标明引用、暂存区、文件及远端影响。
    pub fn effect(self) -> &'static str {
        match self {
            Self::Fetch => "获取当前分支对应的单个远端跟踪引用，不写 FETCH_HEAD",
            Self::Pull => "获取上游，仅快进到已批准版本。跟踪引用改变后需重新核对",
            Self::Push => "将本地分支推送至对应远端分支，可能公开历史",
            Self::NewBranch => "从选中提交创建本地分支，保留当前检出",
            Self::Switch => "切换 HEAD、索引和工作文件",
            Self::DeleteBranch => "移除未被占用且已合并的本地分支及其日志",
            Self::Merge => "合入选中提交，可能产生合并提交或冲突",
            Self::Rebase => "重排基线后的提交并改写当前分支历史，须逐步复核",
            Self::ResetSoft => "移动当前引用，保留暂存区和工作文件",
            Self::ResetMixed => "移动当前引用并重置暂存区，保留工作文件",
            Self::ResetHard => "重置当前引用、暂存区及工作文件，可能丢失本地修改",
            Self::Revert => "将反向补丁应用到当前分支，可能冲突并生成提交",
            Self::Pick => "将选中提交应用到当前分支，可能冲突并生成新提交",
            Self::SaveStash => "储藏已跟踪修改，保留现有暂存条目和未跟踪文件",
            Self::ApplyStash => "将储藏应用到当前工作区，保留原储藏",
            Self::PopStash => "应用成功后移除原储藏，冲突时须核对",
            Self::DropStash => "永久移除选中的储藏引用",
            Self::CreateTag => "在选中提交创建本地标签",
            Self::DeleteTag => "删除指定本地标签，不修改远端",
        }
    }

    /// 需要显式填写或选择的对象。空字符串代表使用当前选择的完整提交。
    pub fn parameter(self) -> Option<&'static str> {
        match self {
            Self::Fetch | Self::Pull | Self::Push => Some("远端名称"),
            Self::Switch | Self::DeleteBranch => Some("本地分支名"),
            Self::NewBranch => Some("新分支名"),
            Self::Rebase => Some("从旧到新编号，输入新顺序，如 2 1"),
            Self::CreateTag | Self::DeleteTag => Some("标签名"),
            Self::ApplyStash | Self::PopStash | Self::DropStash => Some("储藏编号，如 stash@{0}"),
            _ => None,
        }
    }
}

/// 单仓预览只表达目标与阻断项，不提供通用字符串命令执行能力。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Intent {
    /// 预览动作。
    pub action: GitAction,
    /// 已选引用、远端、储藏或新名称。
    pub parameter: String,
    /// 需要提交目标时指定的完整对象。
    pub commit: Option<Oid>,
}

/// 限定已知引用与已核对快照。未合并索引和占用不能被人工批准放宽。
pub fn blockers(history: &History, intent: &Intent) -> Vec<String> {
    use GitAction::*;
    let mut reasons = vec![];
    let mut block = |s: &str| reasons.push(s.to_owned());
    let status = &history.status;
    let name = &intent.parameter;
    let action = intent.action;
    if history.checkout.git_dir != history.checkout.repo.common.path {
        block("受管任务树的写操作需回到原需求")
    }
    if status.changes.iter().any(|c| c.side == Side::Index) && action == ResetSoft {
        block("已有暂存条目，不能自动移动基线")
    }
    if matches!(action, Fetch | Pull | Push) && !matches!(&history.head, Head::Branch(_)) {
        block("远端操作需要明确的本地分支")
    }
    if status.operation.is_some() || status.changes.iter().any(|c| c.side == Side::Conflict) {
        block("存在未完成的 Git 操作或未合并索引");
    }
    if !status.changes.is_empty()
        && matches!(
            action,
            Switch
                | Pull
                | Merge
                | Rebase
                | Revert
                | Pick
                | ResetHard
                | ResetMixed
                | ApplyStash
                | PopStash
        )
    {
        block("暂存区或工作区有修改，请先核对并保护");
    }
    if matches!(
        action,
        NewBranch | Merge | Rebase | ResetSoft | ResetMixed | ResetHard | Revert | Pick | CreateTag
    ) && !intent
        .commit
        .as_ref()
        .is_some_and(|id| history.commits.iter().any(|c| c.oid == *id))
    {
        block("请选择当前提交图中的目标提交");
    }
    if matches!(
        action,
        Pull | Push | Rebase | Merge | Revert | Pick | ResetSoft | ResetMixed | ResetHard
    ) && (!matches!(&history.head, Head::Branch(_)) || history.oid.is_none())
    {
        block("必须处于已有提交的本地分支");
    }
    if matches!(action, Revert | Pick)
        && history
            .commits
            .iter()
            .any(|c| Some(&c.oid) == intent.commit.as_ref() && c.parents.len() > 1)
    {
        block("合并提交需要明确选择主线父对象");
    }
    match action {
        Fetch | Pull | Push => {
            if name.starts_with('-') || !history.remotes.contains(name) {
                block("请指定仓库已登记的远端名称")
            }
            if action == Pull
                && !status
                    .upstream
                    .as_ref()
                    .is_some_and(|s| s.starts_with(&format!("{name}/")))
            {
                block("当前分支未跟踪该远端")
            }
        }
        Switch | NewBranch | DeleteBranch | CreateTag | DeleteTag => {
            let prefix = if matches!(action, CreateTag | DeleteTag) {
                "refs/tags/"
            } else {
                "refs/heads/"
            };
            let exists = history
                .refs
                .iter()
                .any(|r| r.name == format!("{prefix}{name}"));
            if !branch_name(name) {
                block("引用名称无效")
            }
            if matches!(action, NewBranch | CreateTag) == exists {
                block(if exists {
                    "目标引用已存在"
                } else {
                    "目标引用不存在"
                })
            }
            if matches!(action, Switch | NewBranch | DeleteBranch) {
                if matches!(&history.head,Head::Branch(branch) if branch==name) {
                    block("目标是当前分支")
                }
                if history
                    .occupied
                    .iter()
                    .any(|t| matches!(&t.head,Some(Head::Branch(branch)) if branch==name))
                {
                    block("分支已被其他工作树占用")
                }
            }
        }
        ApplyStash | PopStash | DropStash
            if !history.stashes.iter().any(|s| &s.selector == name) =>
        {
            block("储藏编号未核实")
        }
        SaveStash
            if !status
                .changes
                .iter()
                .any(|c| matches!(c.side, Side::Working | Side::Index)) =>
        {
            block("没有可储藏的已跟踪修改")
        }
        _ => {}
    }
    reasons
}

#[cfg(test)]
mod tests;
