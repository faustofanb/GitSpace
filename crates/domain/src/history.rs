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
    /// 仅供 `git blame` 表示尚未提交本地变更行的全零占位对象。
    pub fn uncommitted() -> Self {
        Self("0".repeat(40))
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

/// 昂贵的版本查询由用户显式发起，不在键入期间扫描 Git 对象。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistorySearch {
    /// 在增删改路径中按字面子串查找。
    Path,
    /// 只查实际增删行中的字面内容。
    Delta,
}

/// 未合并索引的只读比较，阶段 1、2、3 分别为基线、当前侧与对方侧。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConflictView {
    /// 对照两边待合并的内容。
    #[default]
    OursTheirs,
    /// 查看当前侧相对基线的修改。
    BaseOurs,
    /// 查看对方侧相对基线的修改。
    BaseTheirs,
    /// 查看工作目录中的手工处理进度。
    OursWorking,
}

impl ConflictView {
    /// 两端来源由索引实际阶段决定。工作文件没有阶段号。
    pub fn stages(self) -> (usize, Option<usize>) {
        match self {
            Self::OursTheirs => (2, Some(3)),
            Self::BaseOurs => (1, Some(2)),
            Self::BaseTheirs => (1, Some(3)),
            Self::OursWorking => (2, None),
        }
    }
    /// 避免将变基时的当前侧解释为固定分支。
    pub fn label(self) -> &'static str {
        match self {
            Self::OursTheirs => "当前侧 → 对方侧",
            Self::BaseOurs => "基线 → 当前侧",
            Self::BaseTheirs => "基线 → 对方侧",
            Self::OursWorking => "当前侧 → 工作文件",
        }
    }
}

/// 对应目标文件中一行的原始提交。行号取该文件自身的位置，不能拿折行后的屏幕索引查询。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineOrigin {
    /// 最后一次修改这行的完整对象名（全 0 表示尚未提交的本地修改）。
    pub oid: Oid,
    /// 来自 Git 历史的作者。
    pub author: String,
    /// 该笔修改的提交日期（`YYYY-MM-DD`，未提交行留空）。
    pub time: String,
    /// 该笔修改的提交主题。
    pub subject: String,
}

impl LineOrigin {
    /// 判断该行是否属于尚未提交的本地修改。
    pub fn is_uncommitted(&self) -> bool {
        self.oid.as_str().bytes().all(|b| b == b'0')
    }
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
    /// 提交正文（首行主题之后的完整多行说明，无正文时为空字符串）。
    #[serde(default)]
    pub body: String,
    /// 作者显示名。
    pub author: String,
    /// 带时区的作者时间。
    pub time: String,
}

/// 远端获取与拉取时的分支同步范围。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchScope {
    /// 仅获取当前检出分支对应的单个远端跟踪分支。
    #[default]
    CurrentBranch,
    /// 获取所选远端的全部远端分支（拉取时仍仅合入当前分支对应的上游提交）。
    AllRemoteBranches,
}

impl FetchScope {
    /// 返回面向界面的中文范围名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::CurrentBranch => "仅当前检出分支",
            Self::AllRemoteBranches => "全部远端分支",
        }
    }
}

/// 远端拉取时将上游变更整合到本地分支的策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullStrategy {
    /// 变基拉取（默认）：可快进时直接快进，分叉时将本地提交变基至上游最新提交之上。
    #[default]
    Rebase,
    /// 合并拉取：可快进时直接快进，分叉时生成合并提交。
    Merge,
}

impl PullStrategy {
    /// 返回面向界面的中文策略名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => "变基",
            Self::Merge => "合并",
        }
    }

    /// 返回该拉取策略的行为与冲突保护说明。
    pub fn effect(self) -> &'static str {
        match self {
            Self::Rebase => {
                "获取上游并将本地提交变基至上游最新提交之上，可快进时直接快进以保持线性历史；遇冲突中止并保留现场"
            }
            Self::Merge => {
                "获取上游并合并到当前分支，可快进时直接快进，分叉时生成合并提交；遇冲突中止并保留现场"
            }
        }
    }
}

/// 按原始拓扑排序推导的显示泳道。连线以半行端点为单位。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    /// 当前节点的列号。
    pub node: usize,
    /// 当前提交节点所属分支的持久颜色槽位。
    pub node_color: usize,
    /// 是否有上方连线。
    pub incoming: bool,
    /// 不经过当前节点的泳道迁移。
    pub continuing: Vec<(usize, usize)>,
    /// 与 `continuing` 一一对应的持续泳道颜色槽位。
    pub continuing_colors: Vec<usize>,
    /// 父节点在下一行的列号。
    pub parents: Vec<usize>,
    /// 与 `parents` 一一对应的父边连线颜色槽位。
    pub parent_colors: Vec<usize>,
}

/// 分配一个尽量不与相邻泳道或当前节点同模撞色的新颜色槽位（调色板周期为 8）。
fn alloc_branch_color(next: &mut usize, avoid_a: Option<usize>, avoid_b: Option<usize>) -> usize {
    const PALETTE_LEN: usize = 8;
    for _ in 0..PALETTE_LEN {
        let candidate = *next;
        *next = next.wrapping_add(1);
        let bucket = candidate % PALETTE_LEN;
        let clash_a = avoid_a.is_some_and(|c| c % PALETTE_LEN == bucket);
        let clash_b = avoid_b.is_some_and(|c| c % PALETTE_LEN == bucket);
        if !clash_a && !clash_b {
            return candidate;
        }
    }
    let fallback = *next;
    *next = next.wrapping_add(1);
    fallback
}

/// 维护尚未走到的父节点集合。合并时分叉并赋予持久分支色，共同祖先只保留一条待接线。
pub fn lanes(commits: &[Commit]) -> Vec<Lane> {
    let mut active: Vec<(&Oid, usize)> = vec![];
    let mut next_color: usize = 0;
    let mut result = Vec::with_capacity(commits.len());
    for commit in commits {
        let found = active.iter().position(|(id, _)| **id == commit.oid);
        let (node, incoming, node_color) = match found {
            Some(idx) => (idx, true, active[idx].1),
            None => {
                let avoid = active.last().map(|(_, c)| *c);
                let color = alloc_branch_color(&mut next_color, avoid, None);
                (active.len(), false, color)
            }
        };
        let old = active.clone();
        if incoming {
            active.remove(node);
        }
        let mut at = node;
        for (p_idx, parent) in commit.parents.iter().enumerate() {
            if !active.iter().any(|(id, _)| *id == parent) {
                // 极宽提交图改用对象号，避免每行保存无限增长的分支连线。
                if active.len() >= 64 {
                    return vec![];
                }
                let p_color = if p_idx == 0 {
                    node_color
                } else {
                    let left = at
                        .checked_sub(1)
                        .and_then(|k| active.get(k))
                        .map(|(_, c)| *c);
                    alloc_branch_color(&mut next_color, Some(node_color), left)
                };
                active.insert(at, (parent, p_color));
                at += 1;
            }
        }
        let mut continuing = Vec::new();
        let mut continuing_colors = Vec::new();
        for (i, (id, col_color)) in old.iter().enumerate() {
            if i == node {
                continue;
            }
            if let Some(pos) = active.iter().position(|(v, _)| v == id) {
                continuing.push((i, pos));
                continuing_colors.push(*col_color);
            }
        }
        let mut parents = Vec::new();
        let mut parent_colors = Vec::new();
        for (p_idx, parent) in commit.parents.iter().enumerate() {
            if let Some((pos, (_, target_color))) =
                active.iter().enumerate().find(|(_, (v, _))| *v == parent)
            {
                parents.push(pos);
                let edge_color = if p_idx == 0 {
                    node_color
                } else {
                    *target_color
                };
                parent_colors.push(edge_color);
            }
        }
        result.push(Lane {
            node,
            node_color,
            incoming,
            continuing,
            continuing_colors,
            parents,
            parent_colors,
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
    /// 只允许用户选定的工作文件或变更块进入索引。
    Stage,
    /// 只还原选中路径的索引，保留工作文件。
    Unstage,
    /// 将全部未暂存与未跟踪文件加入索引。
    StageAll,
    /// 将全部已暂存条目还原到 HEAD，保留工作文件。
    UnstageAll,
    /// 丢弃选中文件的未暂存修改或移除未跟踪文件。
    DiscardFile,
    /// 仅提交主检出明确核准的索引。
    CommitIndex,
    /// 修改尚未推送的末次提交说明，并可选合入已暂存内容。
    AmendCommit,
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
    /// 删除未推送的本地提交。
    DropCommit,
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
    /// 新建并挂载工作树。
    WorktreeAdd,
    /// 移除干净的已登记工作树。
    WorktreeRemove,
    /// 清理失效的工作树注册记录。
    WorktreePrune,
}

impl GitAction {
    /// 权限配置的稳定标识，与界面名称分离。
    pub fn key(self) -> &'static str {
        match self {
            Self::Stage => "index.stage",
            Self::Unstage => "index.unstage",
            Self::StageAll => "index.stage_all",
            Self::UnstageAll => "index.unstage_all",
            Self::DiscardFile => "working.discard",
            Self::CommitIndex => "index.commit",
            Self::AmendCommit => "index.amend",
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
            Self::DropCommit => "commit.drop",
            Self::SaveStash => "stash.save",
            Self::ApplyStash => "stash.apply",
            Self::PopStash => "stash.pop",
            Self::DropStash => "stash.drop",
            Self::CreateTag => "tag.create",
            Self::DeleteTag => "tag.delete",
            Self::WorktreeAdd => "worktree.add",
            Self::WorktreeRemove => "worktree.remove",
            Self::WorktreePrune => "worktree.prune",
        }
    }

    /// 操作菜单从同一份动作表生成。
    pub const ALL: [Self; 30] = [
        Self::Stage,
        Self::Unstage,
        Self::StageAll,
        Self::UnstageAll,
        Self::DiscardFile,
        Self::CommitIndex,
        Self::AmendCommit,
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
        Self::DropCommit,
        Self::SaveStash,
        Self::ApplyStash,
        Self::PopStash,
        Self::DropStash,
        Self::CreateTag,
        Self::DeleteTag,
        Self::WorktreeAdd,
        Self::WorktreeRemove,
        Self::WorktreePrune,
    ];

    /// 已约定的本地化操作名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Stage => "暂存",
            Self::Unstage => "取消暂存",
            Self::StageAll => "全部暂存",
            Self::UnstageAll => "全部取消暂存",
            Self::DiscardFile => "丢弃文件修改",
            Self::CommitIndex => "提交暂存区",
            Self::AmendCommit => "修补未推送提交",
            Self::Fetch => "获取",
            Self::Pull => "拉取",
            Self::Push => "推送",
            Self::NewBranch => "创建分支",
            Self::Switch => "切换分支",
            Self::DeleteBranch => "删除分支",
            Self::Merge => "合并",
            Self::Rebase => "交互式变基",
            Self::ResetSoft => "软重置",
            Self::ResetMixed => "混合重置",
            Self::ResetHard => "硬重置",
            Self::Revert => "还原提交",
            Self::Pick => "优选提交",
            Self::DropCommit => "删除提交",
            Self::SaveStash => "储藏修改",
            Self::ApplyStash => "应用储藏",
            Self::PopStash => "弹出储藏",
            Self::DropStash => "删除储藏",
            Self::CreateTag => "创建标签",
            Self::DeleteTag => "删除标签",
            Self::WorktreeAdd => "创建工作树",
            Self::WorktreeRemove => "移除工作树",
            Self::WorktreePrune => "清理失效工作树",
        }
    }

    /// 在确认前标明引用、暂存区、文件及远端影响。
    pub fn effect(self) -> &'static str {
        match self {
            Self::Stage => "仅写入已核对的索引条目，保留工作文件",
            Self::Unstage => {
                "将选中路径的暂存状态还原到 HEAD，保留工作文件。仅存于索引的内容可能丢失"
            }
            Self::StageAll => "将当前全部未暂存及未跟踪文件加入暂存区",
            Self::UnstageAll => "将当前全部已暂存条目还原到 HEAD，保留工作文件",
            Self::DiscardFile => {
                "还原选中文件的未暂存修改（未跟踪文件将从工作区移除），操作不可恢复"
            }
            Self::CommitIndex => "仅将下列已暂存内容提交到当前本地分支，可能运行仓库钩子，不推送",
            Self::AmendCommit => {
                "修改尚未推送的末次提交说明，并将已暂存内容一并合入（仅限未推送提交）"
            }
            Self::Fetch => "获取当前分支对应的单个远端跟踪引用，不写 FETCH_HEAD",
            Self::Pull => {
                "获取上游并按所选策略整合到当前分支，支持变基或合并；遇冲突中止并保留现场"
            }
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
            Self::DropCommit => {
                "从当前本地分支历史中移除选中提交（仅限未推送提交，遇冲突中止并保留现场）"
            }
            Self::SaveStash => "储藏已跟踪修改，保留现有暂存条目和未跟踪文件",
            Self::ApplyStash => "将储藏应用到当前工作区，保留原储藏",
            Self::PopStash => "应用成功后移除原储藏，冲突时须核对",
            Self::DropStash => "永久移除选中的储藏引用",
            Self::CreateTag => "在选中提交创建本地标签",
            Self::DeleteTag => "删除指定本地标签，不修改远端",
            Self::WorktreeAdd => "从当前检出基线创建独立工作树与新分支",
            Self::WorktreeRemove => "移除无未提交改动的已登记工作树（不强制删除、保留分支）",
            Self::WorktreePrune => "清理磁盘目录已不存在的失效工作树注册信息",
        }
    }

    /// 需要显式填写或选择的对象。空字符串代表使用当前选择的完整提交。
    pub fn parameter(self) -> Option<&'static str> {
        match self {
            Self::CommitIndex => Some("填写本次本地提交说明"),
            Self::AmendCommit => Some("新的提交说明（留空沿用原说明）"),
            Self::Fetch | Self::Pull | Self::Push => Some("远端名称"),
            Self::Switch | Self::DeleteBranch => Some("本地分支名"),
            Self::NewBranch => Some("新分支名"),
            Self::Rebase => Some("从旧到新编号，输入新顺序，如 2 1"),
            Self::CreateTag | Self::DeleteTag => Some("标签名"),
            Self::ApplyStash | Self::PopStash | Self::DropStash => Some("储藏编号，如 stash@{0}"),
            Self::WorktreeAdd => Some("路径|分支名，如 .worktrees/demo|feat/demo"),
            Self::WorktreeRemove => Some("工作树绝对路径"),
            Self::DiscardFile => Some("相对文件路径"),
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

/// 存在未提交修改时阻断切分支、拉取或变基等操作的原因文案（供应用层与桌面端精确识别）。
pub const DIRTY_WORKTREE_REASON: &str = "暂存区或工作区有修改，请先核对并保护";

/// 限定已知引用与已核对快照。未合并索引和占用不能被人工批准放宽。
pub fn blockers(history: &History, intent: &Intent) -> Vec<String> {
    use GitAction::*;
    let mut reasons = vec![];
    let mut block = |s: &str| reasons.push(s.to_owned());
    let status = &history.status;
    let name = &intent.parameter;
    let action = intent.action;
    if status.changes.iter().any(|c| c.side == Side::Index) && action == ResetSoft {
        block("已有暂存条目，不能自动移动基线")
    }
    if matches!(action, Fetch | Pull | Push) && !matches!(&history.head, Head::Branch(_)) {
        block("远端操作需要明确的本地分支")
    }
    if let Some(op) = &status.operation {
        block(&format!(
            "存在未完成的 Git 操作：{op}中，请先继续、跳过或中止该操作"
        ));
    } else if status.changes.iter().any(|c| c.side == Side::Conflict) {
        block("存在未合并的代码冲突，请先解决冲突");
    }
    if !status.changes.is_empty()
        && matches!(
            action,
            Switch
                | Pull
                | Merge
                | Rebase
                | Revert
                | DropCommit
                | ResetHard
                | ResetMixed
                | ApplyStash
                | PopStash
        )
    {
        block(DIRTY_WORKTREE_REASON);
    }
    if action == Pick && status.changes.iter().any(|c| c.side == Side::Index) {
        block("暂存区有未提交变更，优选提交前请先取消暂存、提交或储藏");
    }
    if matches!(
        action,
        NewBranch
            | Merge
            | Rebase
            | ResetSoft
            | ResetMixed
            | ResetHard
            | Revert
            | Pick
            | DropCommit
            | CreateTag
    ) && !intent.commit.as_ref().is_some_and(|id| {
        history.commits.iter().any(|c| c.oid == *id)
            || matches!(action, NewBranch | Merge | CreateTag)
                && history.refs.iter().any(|r| r.commit.as_ref() == Some(id))
    }) {
        block("请选择当前提交图中的目标提交");
    }
    if matches!(
        action,
        Pull | Push
            | Rebase
            | Merge
            | Revert
            | Pick
            | DropCommit
            | ResetSoft
            | ResetMixed
            | ResetHard
            | AmendCommit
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
    if action == DropCommit
        && history
            .commits
            .iter()
            .any(|c| Some(&c.oid) == intent.commit.as_ref() && c.parents.len() != 1)
    {
        block("暂不支持直接删除合并提交或初始根提交");
    }
    match action {
        Stage | Unstage => {
            if !work_path(Path::new(name))
                || !status.changes.iter().any(|c| {
                    c.path == Path::new(name)
                        && if action == Stage {
                            matches!(c.side, Side::Working | Side::New)
                        } else {
                            c.side == Side::Index
                        }
                })
            {
                block("选中的路径或变更侧已失效");
            }
        }
        StageAll => {
            if !status
                .changes
                .iter()
                .any(|c| matches!(c.side, Side::Working | Side::New))
            {
                block("没有可暂存的工作区变更");
            }
        }
        UnstageAll => {
            if !status.changes.iter().any(|c| c.side == Side::Index) {
                block("没有可取消暂存的索引条目");
            }
        }
        DiscardFile => {
            if !work_path(Path::new(name))
                || !status.changes.iter().any(|c| {
                    c.path == Path::new(name) && matches!(c.side, Side::Working | Side::New)
                })
            {
                block("选中的路径没有可丢弃的工作区变更");
            }
        }
        CommitIndex => {
            if !matches!(history.head, Head::Branch(_))
                || !status.changes.iter().any(|c| c.side == Side::Index)
            {
                block("请在本地分支上选择已有暂存内容");
            }
            if name.trim().is_empty()
                || name.len() > 4096
                || name.chars().any(|c| c.is_control() && c != '\n')
            {
                block("请填写提交说明（支持多行，不含控制字符，最多 4096 字节）");
            }
        }
        AmendCommit => {
            let has_staged = status.changes.iter().any(|c| c.side == Side::Index);
            if name.trim().is_empty() && !has_staged {
                block("请填写新提交说明，或先暂存需要合入的改动");
            }
            if name.len() > 4096 || name.chars().any(|c| c.is_control() && c != '\n') {
                block("提交说明不能包含控制字符且最多 4096 字节");
            }
        }
        WorktreeAdd => {
            let Some((rel, branch)) = name.split_once('|') else {
                block("请按「相对路径|分支名」格式填写");
                return reasons;
            };
            if rel.trim().is_empty()
                || rel.starts_with('/')
                || rel.contains("..")
                || !branch_name(branch.trim())
            {
                block("工作树路径须为安全相对路径且分支名合法");
            }
        }
        WorktreeRemove => {
            if name.trim().is_empty()
                || !history
                    .occupied
                    .iter()
                    .any(|o| o.path.to_string_lossy() == name.trim())
            {
                block("仅允许移除当前仓库已登记的独立工作树");
            }
        }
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
