//! 本人单仓动作。批准时重新取得与预览完全一致的快照，并持有登记和物理仓锁。
use super::{delivery::settings, read_json, review::work_stamp, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    history::{GitPreview, HistoryReader, preview_git_tips},
    policy::{Fingerprint, PolicyStore, Source},
    review::ReviewPort,
    trees::TreePort,
};
use gitspace_domain::{
    CheckoutIdentity, Head,
    history::{
        Change, FetchScope, GitAction::*, History, Intent, NO_TRACKED_STASH_REASON, Oid,
        PullStrategy, PushOptions, Side, StashOptions,
    },
    review::{Comparison, Selection, stage_allowed},
};
use gitspace_git::{actions, delivery, review};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// 单个检出由 GitSpace 发起或用户确认接管的进行中操作归属登记（存放在应用数据目录，绝不写入仓库或 `.git`）。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OpProvenanceEntry {
    operation: String,
    #[serde(default)]
    kind: Option<gitspace_domain::history::GitOperationKind>,
    #[serde(default)]
    head_oid: Option<String>,
    #[serde(default)]
    source_oid: Option<String>,
    #[serde(default)]
    taken_over: bool,
    started_at: u64,
}

/// 工作区级 Git 进行中操作归属文件。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct OpProvenanceFile {
    schema_version: u32,
    #[serde(default)]
    entries: BTreeMap<PathBuf, OpProvenanceEntry>,
}

/// 规范化 `git_dir` 路径作为归属登记键。
pub(in crate::registry) fn canonical_git_dir(git_dir: &Path) -> PathBuf {
    git_dir
        .canonicalize()
        .unwrap_or_else(|_| git_dir.to_path_buf())
}

/// 判断已登记的操作类型与实际观测到的 Git 进行中操作类型是否兼容。
fn compatible_kind(
    recorded: gitspace_domain::history::GitOperationKind,
    active: gitspace_domain::history::GitOperationKind,
) -> bool {
    use gitspace_domain::history::GitOperationKind::*;
    match recorded {
        Rebase | RebaseApply => matches!(active, Rebase | RebaseApply),
        Merge => active == Merge,
        CherryPick => matches!(active, CherryPick | Sequencer),
        Revert => matches!(active, Revert | Sequencer),
        Sequencer => matches!(active, Sequencer | CherryPick | Revert),
        Bisect => active == Bisect,
    }
}

/// 判断归属记录（含历史中文标签记录）与当前 `.git` 中观测到的进行中操作类型是否兼容。
fn compatible_provenance(
    git_dir: &Path,
    entry: &OpProvenanceEntry,
    active_kind: gitspace_domain::history::GitOperationKind,
) -> bool {
    use gitspace_domain::history::GitOperationKind::*;
    if let Some(recorded_kind) = entry.kind {
        // 单次操作来源稳定。序列执行和变基可能推进提交，不以第一笔来源判断整个序列。
        if matches!(active_kind, CherryPick | Revert | Merge)
            && !git_dir.join("sequencer").is_dir()
            && let Some(expected) = entry.source_oid.as_deref()
            && gitspace_git::history::single_operation_source(git_dir, active_kind)
                .as_ref()
                .map(Oid::as_str)
                != Some(expected)
        {
            return false;
        }
        return compatible_kind(recorded_kind, active_kind);
    }
    match entry.operation.trim() {
        "pull" | "拉取" => matches!(active_kind, Rebase | RebaseApply | Merge),
        other => gitspace_domain::history::GitOperationKind::from_legacy_label(other)
            .is_some_and(|k| compatible_kind(k, active_kind)),
    }
}

/// 将稳定操作枚举映射为用于策略白名单校验的 `GitAction`。
fn operation_kind_to_git_action(
    git_dir: &Path,
    kind: gitspace_domain::history::GitOperationKind,
) -> gitspace_domain::history::GitAction {
    use gitspace_domain::history::GitOperationKind::*;
    match kind {
        Rebase | RebaseApply => gitspace_domain::history::GitAction::Rebase,
        Merge => gitspace_domain::history::GitAction::Merge,
        Revert => gitspace_domain::history::GitAction::Revert,
        CherryPick => gitspace_domain::history::GitAction::Pick,
        Sequencer => {
            let todo = git_dir.join("sequencer/todo");
            let is_revert = std::fs::read_to_string(&todo)
                .ok()
                .and_then(|txt| {
                    txt.lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty() && !l.starts_with('#'))
                        .map(|l| l == "revert" || l.starts_with("revert "))
                })
                .unwrap_or(false);
            if is_revert {
                gitspace_domain::history::GitAction::Revert
            } else {
                Pick
            }
        }
        Bisect => Switch,
    }
}

/// 局部暂存绑定展示时的两侧内容。审批不接受 UI 提供的替换字节。
#[derive(Clone)]
struct IndexPlan {
    change: Change,
    request: (Selection, Fingerprint),
    partial: Option<Vec<u8>>,
}

/// 用户可见的计划和不可变的请求持有相同的快照。敏感端点只在预览时展示。
#[derive(Clone)]
pub struct ActionPlan {
    preview: GitPreview,
    index: Option<IndexPlan>,
    address: Option<String>,
    fetch_scope: FetchScope,
    pull_strategy: PullStrategy,
    push_options: PushOptions,
    stash_options: StashOptions,
    rebase_messages: BTreeMap<Oid, String>,
    order: Vec<Oid>,
    detail: Vec<String>,
    worktree_dirty: Vec<Change>,
    tips: Vec<Oid>,
    limit: usize,
    shown: std::sync::Arc<History>,
    stamp: Stamp,
    issued: Instant,
    operation: Uuid,
}
impl ActionPlan {
    /// 展示统一应用层的阻断和来源。
    pub fn preview(&self) -> &GitPreview {
        &self.preview
    }
    /// 额外端点、改写提交顺序和钩子说明。
    pub fn detail(&self) -> &[String] {
        &self.detail
    }
    /// 待移除工作树内的未提交变更清单（非空时需用户明确确认丢弃并强制移除）。
    pub fn worktree_dirty(&self) -> &[Change] {
        &self.worktree_dirty
    }
    /// 计划绑定时刻的检出历史快照（供确认弹窗渲染结构化变更文件列表）。
    pub fn shown(&self) -> &History {
        &self.shown
    }
    /// 获取/拉取操作绑定的远端分支同步范围。
    pub fn fetch_scope(&self) -> FetchScope {
        self.fetch_scope
    }
    /// 拉取操作绑定的整合策略（变基或合并）。
    pub fn pull_strategy(&self) -> PullStrategy {
        self.pull_strategy
    }
    /// 推送操作绑定的附加选项（`-u` / `--force-with-lease`）。
    pub fn push_options(&self) -> PushOptions {
        self.push_options
    }
    /// 储藏操作绑定的附加选项（`-m` / `-u` / `--keep-index`）。
    pub fn stash_options(&self) -> &StashOptions {
        &self.stash_options
    }
    /// 交互式变基绑定的逐提交自定义说明覆盖表。
    pub fn rebase_messages(&self) -> &BTreeMap<Oid, String> {
        &self.rebase_messages
    }
}

/// 三方冲突工作台所需的只读阶段快照（Base / Ours / Theirs 与工作区文本）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictThreeWay {
    /// 工作区当前 UTF-8 文本；删除/修改冲突中文件不存在时为 `None`。
    pub working: Option<String>,
    /// 共同基线（阶段 1）UTF-8 文本。
    pub base: Option<String>,
    /// 当前侧（阶段 2）UTF-8 文本。
    pub ours: Option<String>,
    /// 对方侧（阶段 3）UTF-8 文本。
    pub theirs: Option<String>,
    /// 索引中是否存在阶段 1（用于区分已删除与二进制/超限）。
    pub has_base: bool,
    /// 索引中是否存在阶段 2。
    pub has_ours: bool,
    /// 索引中是否存在阶段 3。
    pub has_theirs: bool,
    /// 任一现存阶段或工作区文件为二进制、非 UTF-8 或超过 2 MiB。
    pub binary_or_oversize: bool,
}

/// 主检出未提交变更迁移至新隔离工作树的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrateWorktreeResult {
    /// 新建工作树的检出身份。
    pub checkout: CheckoutIdentity,
    /// 储藏是否在新工作树无冲突弹出。
    pub popped_cleanly: bool,
    /// 面向界面的中文结果摘要。
    pub message: String,
}

/// 引用、索引与工作文件分开审计。绝不保存仓文件正文或远端地址。
#[derive(Clone, Serialize, Deserialize)]
struct Stamp {
    head: Option<Oid>,
    refs: Fingerprint,
    index: Fingerprint,
    work: Fingerprint,
    dirty: usize,
    conflict: bool,
}
impl Stamp {
    /// 按动作类别决定是否需要计算完整索引指纹：索引干净且非索引敏感动作时跳过大仓 `ls-files`。
    fn capture_for_action(
        root: &Path,
        h: &History,
        action: gitspace_domain::history::GitAction,
    ) -> io::Result<Self> {
        let needs_index = matches!(
            action,
            Stage | Unstage | StageAll | UnstageAll | CommitIndex | AmendCommit | SaveStash
        ) || h
            .status
            .changes
            .iter()
            .any(|c| matches!(c.side, Side::Index | Side::Conflict));
        let index = if needs_index {
            Fingerprint::bytes(&review::entries(root, None)?)
        } else {
            Fingerprint::of(&("clean-index", &h.oid))?
        };
        Ok(Self {
            head: h.oid.clone(),
            refs: Fingerprint::of(&(&h.head, &h.refs, &h.stashes, &h.reflog))?,
            index,
            work: work_stamp(root, &h.status.changes)?,
            dirty: h.status.changes.len(),
            conflict: h.status.operation.is_some()
                || h.status
                    .changes
                    .iter()
                    .any(|c| c.side == gitspace_domain::history::Side::Conflict),
        })
    }

    /// 供快速批量索引/丢弃记录审计前后态的轻量快照（不触发 `history_tips`）。
    fn capture_quick(
        root: &Path,
        _git_dir: &Path,
        status: &gitspace_domain::history::Status,
    ) -> io::Result<Self> {
        let head = gitspace_git::head_status(root)
            .ok()
            .and_then(|(_, oid, _)| oid)
            .and_then(|s| Oid::parse(&s));
        Ok(Self {
            head,
            refs: Fingerprint::bytes(b"quick_index"),
            index: Fingerprint::bytes(&review::entries(root, None)?),
            work: work_stamp(root, &status.changes)?,
            dirty: status.changes.len(),
            conflict: status.operation.is_some()
                || status
                    .changes
                    .iter()
                    .any(|c| c.side == gitspace_domain::history::Side::Conflict),
        })
    }
}
/// 先保存意图，确认后态后改写同一收据。中途退出时原操作号不可再用。
#[derive(Serialize, Deserialize)]
struct Receipt {
    checkout: Fingerprint,
    operation: Uuid,
    action: String,
    before: Stamp,
    after: Option<Stamp>,
    plan: Fingerprint,
    target: Option<Oid>,
    started: SystemTime,
    state: String,
}

/// 快速索引暂存/取消暂存及目录批量操作类型（绕过逐行差异指纹与全量历史重载）。
#[derive(Clone, Debug)]
pub enum QuickIndexOp {
    /// 暂存单个工作区变更或未跟踪文件。
    StageFile(Change),
    /// 取消暂存单个索引条目。
    UnstageFile(Change),
    /// 暂存全部未暂存及未跟踪文件。
    StageAll,
    /// 取消暂存全部索引条目。
    UnstageAll,
    /// 批量暂存指定路径集合。
    StagePaths(Vec<std::path::PathBuf>),
    /// 批量取消暂存指定路径集合。
    UnstagePaths(Vec<std::path::PathBuf>),
    /// 批量丢弃已跟踪工作区修改（需确认弹窗）。
    DiscardTrackedPaths(Vec<std::path::PathBuf>),
    /// 批量删除未跟踪文件（需确认弹窗）。
    DeleteUntrackedPaths(Vec<std::path::PathBuf>),
    /// 将指定相对路径追加至仓库 `.gitignore` 并刷新工作区状态。
    IgnorePath(std::path::PathBuf),
    /// 局部暂存指定变更块或行（非破坏性快速路径，带证据指纹校验）。
    StageSelection {
        /// 目标工作区变更项。
        change: Change,
        /// 选中的变更块或行集合。
        selection: Selection,
        /// 查看差异时捕获的两侧与行划分指纹。
        evidence: Fingerprint,
    },
    /// 局部取消暂存指定变更块或行（非破坏性快速路径，带证据指纹校验）。
    UnstageSelection {
        /// 目标已暂存变更项。
        change: Change,
        /// 选中的变更块或行集合。
        selection: Selection,
        /// 查看差异时捕获的两侧与行划分指纹。
        evidence: Fingerprint,
    },
    /// 局部丢弃指定工作区变更块或行（破坏性操作，写审计收据且必须经确认弹窗）。
    DiscardSelection {
        /// 目标工作区变更项。
        change: Change,
        /// 选中的变更块或行集合。
        selection: Selection,
        /// 查看差异时捕获的两侧与行划分指纹。
        evidence: Fingerprint,
    },
}

/// 快速索引操作完成后返回的最新工作区状态与提示文案。
#[derive(Clone, Debug)]
pub struct QuickIndexResult {
    /// 最新 `git status` 快照。
    pub status: gitspace_domain::history::Status,
    /// 面向状态栏的简短结果文案。
    pub message: String,
}

/// 单仓历史只显示真实后态，缺失不能推断为成功或失败。
#[derive(Clone)]
pub struct ActionRecord {
    /// 固定命令名称与状态。
    pub title: String,
    /// 前后对象和内容摘要，绝不保存用户工作文件。
    pub detail: String,
    /// 中断、冲突或无法证明。
    pub pending: bool,
}
impl Receipt {
    /// 写入时处于 started 的记录即使现场无变更，也可能有未知远端副作用。
    fn display(&self) -> ActionRecord {
        let pending = self.state != "verified" || self.after.as_ref().is_none_or(|s| s.conflict);
        let label = gitspace_domain::history::GitAction::ALL
            .into_iter()
            .find(|v| v.key() == self.action)
            .map_or("未知操作", |v| v.label());
        let summary = |s: &Stamp| {
            format!(
                "HEAD {} · 引用 {} · 索引 {} · 工作文件 {} · {} 条变更",
                s.head.as_ref().map_or("无", Oid::as_str),
                s.refs.0,
                s.index.0,
                s.work.0,
                s.dirty
            )
        };
        ActionRecord {
            title: format!("{} · {label}", if pending { "待核" } else { "已回读" }),
            detail: format!(
                "{} · 目标 {}\n之前 {}\n之后 {}\n{}",
                self.operation,
                self.target.as_ref().map_or("无", Oid::as_str),
                summary(&self.before),
                self.after.as_ref().map_or_else(|| "未回读".into(), summary),
                if pending {
                    "先核对现场及远端，不会自动重做"
                } else {
                    "仅代表当时结果"
                }
            ),
            pending,
        }
    }
}
/// 单仓动作预检的扩展选项（收敛 `prepare_action_*` 多层重载，避免参数爆炸）。
#[derive(Clone, Debug, Default)]
pub struct ActionPlanOptions {
    /// 远端获取/拉取的分支同步范围。
    pub fetch_scope: FetchScope,
    /// 拉取整合策略。
    pub pull_strategy: PullStrategy,
    /// 推送扩展选项。
    pub push_options: PushOptions,
    /// 储藏选项。
    pub stash_options: StashOptions,
    /// 交互式变基逐笔说明覆盖。
    pub rebase_messages: BTreeMap<Oid, String>,
}

impl LocalWorkspace {
    /// 打开单仓页时读本检出的最近收据，不在启动时全量扫描其他仓。
    pub fn action_records(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
    ) -> io::Result<Vec<ActionRecord>> {
        self.checkout_root(co)?;
        let key = Fingerprint::of(co)?;
        let prefix = format!("action-{}-", key.0);
        let mut rows = vec![];
        for entry in std::fs::read_dir(self.registry.folder(co.repo.workspace))? {
            let entry = entry?;
            let file = entry.file_name();
            let Some(id) = file
                .to_str()
                .and_then(|s| s.strip_prefix(&prefix))
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if !entry.file_type()?.is_file() {
                return Err(io::Error::other("收据不是独立文件"));
            }
            rows.push((entry.metadata()?.modified()?, id, entry.path()));
        }
        rows.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
        let mut out = vec![];
        for (_, id, path) in rows.into_iter().take(64) {
            let receipt: Receipt = super::read_json(&path)?;
            if receipt.checkout != key || receipt.operation != id {
                return Err(io::Error::other("单仓收据身份不符"));
            }
            out.push(receipt.display());
        }
        Ok(out)
    }
    /// 仅独立主目录可走单仓动作。模板、任务分工和未完成操作保留各自入口。
    pub fn prepare_action(
        &self,
        shown: std::sync::Arc<History>,
        start: Option<Oid>,
        limit: usize,
        intent: Intent,
    ) -> io::Result<ActionPlan> {
        self.prepare_action_tips(shown, start.into_iter().collect(), limit, intent)
    }
    /// 经过分支筛选时保存完整的拓扑起点，供确认时再次查询。
    pub fn prepare_action_tips(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
    ) -> io::Result<ActionPlan> {
        self.build_plan(
            shown,
            tips,
            limit,
            intent,
            None,
            ActionPlanOptions::default(),
        )
    }

    /// 经过分支筛选时保存完整拓扑起点，并显式绑定远端获取/拉取范围（拉取默认使用变基）。
    pub fn prepare_action_tips_with_scope(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        fetch_scope: FetchScope,
    ) -> io::Result<ActionPlan> {
        self.prepare_action_tips_with_options(
            shown,
            tips,
            limit,
            intent,
            fetch_scope,
            PullStrategy::default(),
        )
    }

    /// 经过分支筛选时保存完整拓扑起点，并显式绑定远端获取/拉取范围与拉取整合策略。
    pub fn prepare_action_tips_with_options(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
    ) -> io::Result<ActionPlan> {
        self.prepare_action_with(
            shown,
            tips,
            limit,
            intent,
            ActionPlanOptions {
                fetch_scope,
                pull_strategy,
                ..ActionPlanOptions::default()
            },
        )
    }

    /// 完整参数的动作预检入口，通过 `ActionPlanOptions` 传递同步、推送、储藏及变基说明覆盖选项。
    pub fn prepare_action_with(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        options: ActionPlanOptions,
    ) -> io::Result<ActionPlan> {
        self.build_plan(shown, tips, limit, intent, None, options)
    }

    /// 从当前变更行发起，按已加载的两侧指纹重算候选内容，不信任陈旧的行号。
    pub fn prepare_index(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        change: &Change,
        selection: Selection,
        displayed: Fingerprint,
    ) -> io::Result<ActionPlan> {
        if !shown.status.changes.contains(change) {
            return Err(io::Error::other("所选变更尚未刷新"));
        }
        let intent = Intent {
            action: if change.side == Side::Index {
                Unstage
            } else {
                Stage
            },
            parameter: change
                .path
                .to_str()
                .ok_or_else(|| io::Error::other("该路径无法安全显示"))?
                .into(),
            commit: None,
        };
        self.build_plan(
            shown,
            tips,
            limit,
            intent,
            Some((selection, displayed)),
            ActionPlanOptions::default(),
        )
    }

    /// 所有单仓变更共享同一权限、占用检查和失效策略。
    fn build_plan(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        request: Option<(Selection, Fingerprint)>,
        options: ActionPlanOptions,
    ) -> io::Result<ActionPlan> {
        let ActionPlanOptions {
            fetch_scope,
            pull_strategy,
            push_options,
            stash_options,
            rebase_messages,
        } = options;
        let co = &shown.checkout;
        let root = self.checkout_root(co)?;
        let mut preview = preview_git_tips(
            &self.registry,
            self,
            &self.catalog,
            &shown,
            &tips,
            limit,
            intent,
        )?;
        let action = preview.intent.action;
        if action == SaveStash && stash_options.include_untracked {
            let has_untracked = shown.status.changes.iter().any(|c| c.side == Side::New);
            if has_untracked {
                preview.reasons.retain(|r| r != NO_TRACKED_STASH_REASON);
            }
        }
        if action == SaveStash {
            let msg = stash_options.message.trim();
            if msg.len() > 200 || msg.chars().any(char::is_control) {
                preview
                    .reasons
                    .push("储藏说明不能包含控制字符且最多 200 字节".into());
            }
        }
        let primary_co = self
            .catalog
            .find(co.repo.workspace)
            .ok()
            .and_then(|entry| self.registry.read(entry).ok())
            .and_then(|profile| profile.repositories.into_iter().find(|r| r.repo == co.repo))
            .unwrap_or_else(|| co.clone());
        let journal = self.journal(&primary_co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            || (action == DeleteBranch
                && journal
                    .bindings
                    .iter()
                    .any(|b| preview.intent.parameter == b.branch))
        {
            preview
                .reasons
                .push("当前或目标分支存在进行中任务或绑定，请核对后再操作".into());
        }
        if self.registry.manual(co.repo.workspace)? {
            preview.reasons.push("本区人工验收保护中".into())
        }
        let hooks = delivery::hooks_with_common(&root, &co.repo.common.path)?;
        let config = settings(&co.repo.common.path, &[hooks.clone(), hooks.clone()])?;
        let stamp = Stamp::capture_for_action(&root, &shown, action)?;
        let mut detail = vec![format!(
            "HEAD {} · 索引 {} · 工作区 {}",
            stamp.head.as_ref().map_or("未提交", Oid::as_str),
            stamp.index.0,
            stamp.work.0
        )];
        let mut index = None;
        if matches!(action, Stage | Unstage) {
            let request =
                request.ok_or_else(|| io::Error::other("请从当前文件差异确认索引变更"))?;
            let change = shown
                .status
                .changes
                .iter()
                .find(|c| {
                    c.path == Path::new(&preview.intent.parameter)
                        && (c.side == Side::Index) == (action == Unstage)
                })
                .ok_or_else(|| io::Error::other("变更已失效"))?;
            let sides = self.checkout_sides(co, shown.oid.as_ref(), change)?;
            let lines = if gitspace_domain::review::can_stage_parts(change, sides.ordinary)
                && sides.left != sides.right
            {
                Comparison::text(&sides.left, &sides.right)
            } else {
                None
            };
            if sides.identity(lines.as_ref())? != request.1 {
                return Err(io::Error::other("所选文件内容已变，请刷新后重新选择"));
            }
            let mut partial = None;
            if action == Stage {
                let mixed = shown
                    .status
                    .changes
                    .iter()
                    .any(|c| c.side == Side::Index && c.path == change.path);
                stage_allowed(change, mixed, sides.ordinary, &request.0)
                    .map_err(io::Error::other)?;
                if request.0 != Selection::File {
                    let lines = lines.ok_or_else(|| io::Error::other("此文件无法分块暂存"))?;
                    let bytes = lines.stage(&request.0).map_err(io::Error::other)?;
                    if bytes == sides.left {
                        return Err(io::Error::other("选中区间未产生索引变更"));
                    }
                    if let Selection::Hunk(id) = request.0 {
                        let mut added = 0;
                        let mut removed = 0;
                        for line in lines.0.iter().filter(|l| l.hunk == Some(id)) {
                            if line.new.is_some() {
                                added += 1;
                            } else {
                                removed += 1;
                            }
                        }
                        detail.insert(0, format!("变更块 {id}   +{added}   −{removed}"));
                    }
                    detail.push(format!("候选内容 {}", Fingerprint::bytes(&bytes).0));
                    partial = Some(bytes);
                }
            } else if request.0 != Selection::File {
                return Err(io::Error::other("请逐文件核对取消暂存"));
            }
            if let Some(old) = &change.previous {
                detail.push(format!("原路径 {}", old.display()));
            }
            index = Some(IndexPlan {
                change: change.clone(),
                request,
                partial,
            });
        }
        if matches!(action, StageAll | UnstageAll) {
            let list: Vec<_> = shown
                .status
                .changes
                .iter()
                .filter(|c| {
                    if action == StageAll {
                        matches!(c.side, Side::Working | Side::New)
                    } else {
                        c.side == Side::Index
                    }
                })
                .collect();
            for file in list.iter().take(20) {
                detail.push(format!(
                    "{}   {}{}",
                    file.code,
                    file.previous
                        .as_ref()
                        .map(|s| format!("{} → ", s.display()))
                        .unwrap_or_default(),
                    file.path.display()
                ));
            }
            if list.len() > 20 {
                detail.push(format!("… 其余 {} 个文件", list.len() - 20));
            }
        }
        if action == DiscardFile {
            detail.push(format!(
                "将丢弃工作区修改或移除未跟踪文件：{name}（不可恢复）",
                name = preview.intent.parameter
            ));
        }
        if matches!(action, CommitIndex | AmendCommit) {
            if action == AmendCommit {
                if let Some(head) = shown.oid.as_ref()
                    && delivery::known_shared(&root, head)?
                {
                    preview
                        .reasons
                        .push("末次提交已推送或被远端/标签引用，禁止修补".into());
                } else if preview.intent.parameter.trim().is_empty() {
                    detail.push("将沿用原提交说明并合入已暂存变更".into());
                } else {
                    detail.push("将更新末次提交说明并合入已暂存变更（若有）".into());
                }
            }
            for file in shown
                .status
                .changes
                .iter()
                .filter(|c| c.side == Side::Index)
            {
                detail.push(format!(
                    "{}   {}{}",
                    file.code,
                    file.previous
                        .as_ref()
                        .map(|s| format!("{} → ", s.display()))
                        .unwrap_or_default(),
                    file.path.display()
                ));
            }
        }
        let mut order = vec![];
        let mut address = None;
        let mut worktree_dirty = vec![];
        if action == WorktreeRemove && preview.reasons.is_empty() {
            let target_raw = preview.intent.parameter.trim();
            let wt_path = shown
                .occupied
                .iter()
                .find(|o| o.path.to_string_lossy() == target_raw)
                .map(|o| o.path.clone())
                .unwrap_or_else(|| std::path::PathBuf::from(target_raw));
            if wt_path.is_dir()
                && let Ok(wt_git_dir) = actions::resolve_git_dir(&wt_path)
                && let Ok(st) = gitspace_git::history::read_status(&wt_path, &wt_git_dir)
                && !st.changes.is_empty()
            {
                detail.push(format!(
                    "检测到 {} 项未提交或未跟踪变更；确认后将强制移除工作树并丢弃这些变更（保留分支）",
                    st.changes.len()
                ));
                worktree_dirty = st.changes;
            }
            if let Some((_, bound)) = self.find_managed_binding_for_path(co, &wt_path)
                && let Some(owner) = &bound.owner
            {
                detail.push(format!(
                    "该工作树绑定于受管需求 {}（第 {} 轮，分支 {}）；建议在「需求 → 4 交付与清理」收尾。若在此直接移除，将同步解除该仓受管绑定并保留本地分支，后续可在需求页重新挂载或外部交付结案。",
                    owner.key.id, owner.round, bound.branch
                ));
            }
        }
        if matches!(
            action,
            Merge | Pick | Rebase | DropCommit | Revert | Pull | Push | CommitIndex | AmendCommit
        ) {
            detail.push(format!(
                "仅确认执行后才允许运行仓钩子 · {}",
                hooks.display()
            ));
        }
        if matches!(
            action,
            Switch | Merge | Pull | Revert | Rebase | DropCommit | ApplyStash | PopStash
        ) {
            detail.push("Git 将保留无关的本地忽略文件，遇到冲突时中止并保留现场".into());
        } else if action == Pick {
            if let Some(target_oid) = preview.target.as_ref() {
                let collisions = delivery::commit_collides_with_ignored(&root, target_oid)?;
                if !collisions.is_empty() {
                    let sample = collisions
                        .iter()
                        .take(5)
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join("、");
                    let more = if collisions.len() > 5 {
                        format!(" 等 {} 项", collisions.len())
                    } else {
                        String::new()
                    };
                    preview.reasons.push(format!(
                        "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再拣选"
                    ));
                } else {
                    detail.push("未发现与本地忽略文件的路径碰撞，无关忽略目录（如 target/node_modules）将原样保留".into());
                }
            }
            if !shown.status.changes.is_empty() && preview.reasons.is_empty() {
                detail.push(format!(
                    "当前工作区存在 {} 项未暂存或未跟踪变更；无路径重叠与冲突时将保留这些改动并完成拣选，如遇重叠或冲突将中止并保留现场",
                    shown.status.changes.len()
                ));
            }
        } else if action == ResetHard
            && let Some(target_oid) = preview.target.as_ref()
        {
            let collisions = delivery::reset_collides_with_ignored(&root, target_oid)?;
            if !collisions.is_empty() {
                let sample = collisions
                    .iter()
                    .take(5)
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                let more = if collisions.len() > 5 {
                    format!(" 等 {} 项", collisions.len())
                } else {
                    String::new()
                };
                preview.reasons.push(format!(
                    "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再硬重置"
                ));
            } else {
                detail.push(
                    "未发现与本地忽略文件的路径碰撞，无关忽略目录（如 target/node_modules）将原样保留"
                        .into(),
                );
            }
        }
        if preview.reasons.is_empty() && matches!(action, Fetch | Pull | Push) {
            let url = actions::endpoint(&root, &preview.intent.parameter, action == Push)?;
            if action == Fetch && fetch_scope == FetchScope::AllRemoteBranches {
                detail.push(format!(
                    "{url} · 同步远端全部远程分支 (refs/heads/* → refs/remotes/{}/*)",
                    preview.intent.parameter
                ));
            } else if action == Pull && fetch_scope == FetchScope::AllRemoteBranches {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!(
                    "{url} · 同步全部远端分支，按{}拉取整合 refs/heads/{branch}",
                    pull_strategy.label()
                ));
            } else if action == Pull {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!(
                    "{url} · 仅同步当前分支 refs/heads/{branch}，采用{}拉取",
                    pull_strategy.label()
                ));
            } else if action == Fetch {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!("{url} · 仅同步当前分支 refs/heads/{branch}"));
            } else {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!("{url} · refs/heads/{branch}"));
                if push_options.set_upstream {
                    detail.push(format!(
                        "推送成功后将绑定上游跟踪分支 {}/{}",
                        preview.intent.parameter, branch
                    ));
                }
                if push_options.force_with_lease {
                    detail.push(
                        "高危提示：将启用 --force-with-lease 覆盖远端历史（若远端出现未获取的新提交将自动拒绝）"
                            .into(),
                    );
                }
            }
            if let Some((ahead, behind)) = shown.status.ahead_behind {
                if action == Pull && ahead > 0 && behind > 0 {
                    let msg = match pull_strategy {
                        PullStrategy::Rebase => format!(
                            "本地领先 {ahead} 笔且落后 {behind} 笔，分支已分叉，将把本地提交变基到远端最新提交之上；如遇冲突将中止并交由冲突解决器处理"
                        ),
                        PullStrategy::Merge => format!(
                            "本地领先 {ahead} 笔且落后 {behind} 笔，分支已分叉，将自动生成合并提交；如遇冲突将中止并交由冲突解决器处理"
                        ),
                    };
                    detail.push(msg);
                } else if action == Push && behind > 0 {
                    detail.push(format!(
                        "当前分支落后远端 {behind} 笔，建议先执行「拉取」合入上游变更后再推送"
                    ));
                }
            }
            address = Some(url);
        }
        if preview.reasons.is_empty()
            && action == DropCommit
            && let (Some(target_oid), Some(head_oid)) =
                (preview.target.as_ref(), shown.oid.as_ref())
        {
            if !gitspace_git::history::ancestor(&root, target_oid, head_oid)? {
                preview
                    .reasons
                    .push("目标提交不在当前分支历史上，无法删除".into());
            } else if delivery::known_shared(&root, target_oid)? {
                preview.reasons.push(
                    "该提交已推送或被远端/标签引用，禁止直接删除；如需撤销请使用「还原提交」"
                        .into(),
                );
            } else {
                let collisions = delivery::commit_collides_with_ignored(&root, target_oid)?;
                if !collisions.is_empty() {
                    let sample = collisions
                        .iter()
                        .take(5)
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join("、");
                    let more = if collisions.len() > 5 {
                        format!(" 等 {} 项", collisions.len())
                    } else {
                        String::new()
                    };
                    preview.reasons.push(format!(
                        "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再删除"
                    ));
                } else {
                    let subject = shown
                        .commits
                        .iter()
                        .find(|c| &c.oid == target_oid)
                        .map_or("", |c| c.subject.as_str());
                    detail.push(format!(
                        "将从当前本地分支移除提交 {}（{subject}）并重放其后续提交",
                        target_oid.short()
                    ));
                }
            }
        }
        if action == SaveStash {
            let mut flags = Vec::new();
            if stash_options.include_untracked {
                flags.push("含未跟踪文件 (-u)");
            }
            if stash_options.keep_index {
                flags.push("保留暂存区 (--keep-index)");
            } else {
                flags.push("一并储藏暂存区");
            }
            let msg = stash_options.message.trim();
            if msg.is_empty() {
                detail.push(format!("储藏选项：{}", flags.join(" · ")));
            } else {
                detail.push(format!("储藏选项：{} · 说明「{msg}」", flags.join(" · ")));
            }
        }
        if preview.reasons.is_empty() && action == Rebase {
            let old = || io::Error::other("请选取当前分支 1–32 笔本地线性提交之前的基线");
            let base = preview.target.as_ref().ok_or_else(old)?;
            let head = shown.oid.as_ref().ok_or_else(old)?;
            let mut ids = vec![];
            let mut parent = base.clone();
            for c in delivery::candidates(&root, base, head)? {
                if c.parent.as_ref() != Some(&parent)
                    || c.paths.is_empty()
                    || ids.len() >= 32
                    || delivery::known_shared(&root, &c.oid)?
                {
                    return Err(old());
                }
                parent = c.oid.clone();
                ids.push(c.oid);
            }
            detail.push(format!(
                "原序，从旧到新 · {}",
                ids.iter()
                    .enumerate()
                    .map(|(i, id)| format!("{} {}", i + 1, id.short()))
                    .collect::<Vec<_>>()
                    .join(" · ")
            ));
            match actions::parse_rebase_plan(&preview.intent.parameter, &ids) {
                Ok(plan) => {
                    for (oid, msg) in &rebase_messages {
                        if !ids.contains(oid) {
                            preview
                                .reasons
                                .push(format!("自定义说明引用了范围外提交 {}", oid.short()));
                        } else if msg.trim().is_empty()
                            || msg.len() > 4096
                            || msg.chars().any(|c| c.is_control() && c != '\n')
                        {
                            preview.reasons.push(format!(
                                "提交 {} 的自定义说明无效（须非空、最多 4096 字节且无控制字符）",
                                oid.short()
                            ));
                        }
                    }
                    let summary = plan
                        .iter()
                        .map(|(op, id)| {
                            let label = match op.as_str() {
                                "pick" => "保留",
                                "reword" => "改说明",
                                "squash" => "合并",
                                "fixup" => "压缩",
                                "drop" => "丢弃",
                                _ => op.as_str(),
                            };
                            format!("{label} {}", id.short())
                        })
                        .collect::<Vec<_>>()
                        .join(" → ");
                    detail.push(format!("确认这些提交从未共享。计划 · {summary}"));
                    order = plan.into_iter().map(|(_, id)| id).collect();
                }
                Err(e) => preview.reasons.push(if e.to_string().contains("变基计划") {
                    e.to_string()
                } else {
                    "输入全部原序编号，或使用可视化变基编辑器选择顺序与动作".into()
                }),
            }
        }
        preview.digest = Fingerprint::of(&(
            &preview.digest,
            &stamp,
            index.as_ref().map(|i| &i.request),
            &config,
            &address,
            &order,
            &journal,
            &detail,
            &worktree_dirty,
            fetch_scope,
            pull_strategy,
            push_options,
            &stash_options,
            &rebase_messages,
        ))?;
        Ok(ActionPlan {
            index,
            preview,
            stamp,
            detail,
            worktree_dirty,
            order,
            address,
            fetch_scope,
            pull_strategy,
            push_options,
            stash_options,
            rebase_messages,
            tips,
            limit,
            shown,
            operation: Uuid::new_v4(),
            issued: Instant::now(),
        })
    }

    /// 从预览原样复建并持锁复核。命令即使失败也回读现场，不自动回滚用户操作。
    pub fn execute_action(&self, plan: &ActionPlan) -> io::Result<String> {
        let (msg, _) = self.execute_action_with_after(plan, |_, _| None)?;
        Ok(msg)
    }

    /// 共享执行内核：复核完成后立即释放 `workspace.lock`（保留物理仓锁），
    /// 仅对可能运行钩子或网络凭据助手的动作装配工具链 `PATH`。
    /// `load_after` 返回 `Some(res)` 时复用该后态快照，返回 `None` 时自动回退轻量 `history_after_action`。
    pub fn execute_action_with_after(
        &self,
        plan: &ActionPlan,
        load_after: impl FnOnce(&Self, bool) -> Option<io::Result<History>>,
    ) -> io::Result<(String, History)> {
        let co = &plan.shown.checkout;
        let ws_lock = self.registry.lock_workspace(co.repo.workspace)?;
        let _repo = self.repo_lock(co)?;
        let old = &plan.preview;
        let fresh = self.build_plan(
            plan.shown.clone(),
            plan.tips.clone(),
            plan.limit,
            old.intent.clone(),
            plan.index.as_ref().map(|i| i.request.clone()),
            ActionPlanOptions {
                fetch_scope: plan.fetch_scope,
                pull_strategy: plan.pull_strategy,
                push_options: plan.push_options,
                stash_options: plan.stash_options.clone(),
                rebase_messages: plan.rebase_messages.clone(),
            },
        )?;
        if plan.issued.elapsed() >= Duration::from_secs(300) {
            return Err(io::Error::other(
                "批准已超过 5 分钟有效期，请重新核对影响后再执行",
            ));
        }
        if !old.reasons.is_empty() {
            return Err(io::Error::other(format!(
                "操作存在阻断项，无法执行：{}",
                old.reasons.join("；")
            )));
        }
        if !fresh.preview.reasons.is_empty() {
            return Err(io::Error::other(format!(
                "执行前复核发现新阻断项：{}",
                fresh.preview.reasons.join("；")
            )));
        }
        if fresh.preview.digest != old.digest {
            return Err(io::Error::other(
                "仓库状态、分支或配置在预览后发生变化，请刷新并重新核对后再执行",
            ));
        }
        let root = self.checkout_root(co)?;
        let file = self.registry.folder(co.repo.workspace).join(format!(
            "action-{}-{}.json",
            Fingerprint::of(co)?.0,
            plan.operation
        ));
        let mut receipt = Receipt {
            checkout: Fingerprint::of(co)?,
            operation: plan.operation,
            action: old.intent.action.key().into(),
            before: plan.stamp.clone(),
            after: None,
            plan: old.digest.clone(),
            target: old.target.clone(),
            started: SystemTime::now(),
            state: "started".into(),
        };
        write_json(&file, &receipt, false)?;
        let provenance_spec = match old.intent.action {
            Merge => Some((
                "merge",
                Some(gitspace_domain::history::GitOperationKind::Merge),
            )),
            Pull => Some(("pull", None)),
            Pick => Some((
                "cherry_pick",
                Some(gitspace_domain::history::GitOperationKind::CherryPick),
            )),
            Revert => Some((
                "revert",
                Some(gitspace_domain::history::GitOperationKind::Revert),
            )),
            Rebase | DropCommit => Some((
                "rebase",
                Some(gitspace_domain::history::GitOperationKind::Rebase),
            )),
            _ => None,
        };
        let tracks_provenance = provenance_spec.is_some();
        if let Some((op_key, op_kind)) = provenance_spec {
            self.record_op_provenance_entry(
                co,
                op_key,
                op_kind,
                plan.shown.oid.as_ref().map(Oid::as_str),
                old.target.as_ref().map(Oid::as_str),
                false,
            )?;
        }
        // 复核与意图落盘完成后释放工作区级锁，避免慢 Git/网络命令阻塞同工作区其他仓库或文档写入；
        // 整个执行与回读阶段仍由物理仓锁 `_repo` 独占保护。
        drop(ws_lock);
        let outcome = if let Some(i) = &fresh.index {
            let restore = (old.intent.action == Unstage).then_some(plan.shown.oid.as_ref());
            self.publish_index(co, &i.change, i.partial.as_deref(), restore, || {
                let inspected =
                    gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?;
                let mut status = gitspace_git::history::read_status(&root, &co.git_dir)?;
                if status.operation.as_deref() != Some("索引被锁定") {
                    return Err(io::Error::other("索引锁已失效或有其他未结束操作"));
                }
                status.operation = None;
                status.operation_kind = None;
                status.operation_detail = None;
                let mut now = (*plan.shown).clone();
                now.status = status;
                if inspected.head != plan.shown.head
                    || inspected.oid.as_deref() != plan.shown.oid.as_ref().map(Oid::as_str)
                    || now.status != plan.shown.status
                    || Fingerprint::of(&Stamp::capture_for_action(&root, &now, old.intent.action)?)?
                        != Fingerprint::of(&plan.stamp)?
                {
                    return Err(io::Error::other("索引锁内核对发现外部变化"));
                }
                Ok(())
            })
            .and_then(|expected| {
                let published = super::read_regular(&co.git_dir.join("index"), 64 * 1024 * 1024)?;
                let entries = review::entries(&root, None)?;
                if Fingerprint::of(&(Fingerprint::bytes(&published), Fingerprint::bytes(&entries)))?
                    != expected
                {
                    return Err(io::Error::other("索引发布后再次变化，请核对现场"));
                }
                Ok(())
            })
        } else {
            let needs_toolchain = matches!(
                old.intent.action,
                Merge
                    | Pick
                    | Revert
                    | Rebase
                    | DropCommit
                    | CommitIndex
                    | AmendCommit
                    | Fetch
                    | Pull
                    | Push
            );
            let effective_path = needs_toolchain.then(|| {
                let toolchain = self
                    .registry
                    .load_cicd_config_v2(co.repo.workspace)
                    .map(|cfg| crate::cicd::v2::migrate::toolchain_v2_to_v1(&cfg.runner.toolchain))
                    .unwrap_or_default();
                crate::cicd::build_effective_toolchain_env_for_dir(&toolchain, &[], Some(&root)).0
            });
            actions::execute_with(
                &root,
                &plan.shown,
                &old.intent,
                actions::ExecuteOptions {
                    address: fresh.address.as_deref(),
                    order: &fresh.order,
                    extra_path: effective_path.as_deref(),
                    force_worktree: !fresh.worktree_dirty.is_empty(),
                    fetch_scope: fresh.fetch_scope,
                    pull_strategy: fresh.pull_strategy,
                    push_options: fresh.push_options,
                    stash_options: Some(&fresh.stash_options),
                    rebase_messages: Some(&fresh.rebase_messages),
                },
            )
        };
        let is_index_action = matches!(old.intent.action, Stage | Unstage | StageAll | UnstageAll);
        let h = if is_index_action {
            let inspected =
                gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?;
            let mut updated = (*plan.shown).clone();
            updated.head = inspected.head;
            updated.oid = inspected.oid.as_deref().and_then(Oid::parse);
            updated.status = gitspace_git::history::read_status(&root, &co.git_dir)?;
            self.annotate_operation_ownership(co, &mut updated.status);
            updated
        } else {
            match load_after(self, outcome.is_ok()) {
                Some(res) => res?,
                None => {
                    let need_head_commit = matches!(old.intent.action, CommitIndex | AmendCommit);
                    self.history_after_action(co, need_head_commit)?
                }
            }
        };
        if tracks_provenance
            && h.status.operation_kind.is_none()
            && h.status
                .operation_detail
                .as_ref()
                .and_then(|d| d.lock.as_ref())
                .is_none()
        {
            self.clear_op_provenance(co);
        }
        let after = Stamp::capture_for_action(&root, &h, old.intent.action)?;
        let verified = outcome.is_ok()
            && (old.intent.action != SaveStash
                || !plan.stash_options.keep_index
                || after.index == plan.stamp.index)
            && (!matches!(old.intent.action, Stage | Unstage | StageAll | UnstageAll)
                || after.index != plan.stamp.index)
            && !after.conflict
            && verify_after(&root, &plan.shown, &h, old, plan.pull_strategy)?;
        let verify_reason = if after.conflict {
            "存在未解决的代码冲突"
        } else if after.dirty > 0
            && matches!(
                old.intent.action,
                Switch | Pull | Merge | Revert | Rebase | DropCommit | ResetHard
            )
        {
            "工作区仍有未提交变更"
        } else {
            "分支或目标提交未按预期更新"
        };
        let result = format!(
            "{} · {} → {} · 变更 {} · 收据 {}",
            old.intent.action.label(),
            plan.stamp.head.as_ref().map_or("无", Oid::short),
            after.head.as_ref().map_or("无", Oid::short),
            after.dirty,
            plan.operation
        );
        receipt.after = Some(after);
        receipt.state = if verified {
            "verified".into()
        } else {
            "check_actual_state".into()
        };
        write_json(&file, &receipt, true)?;
        outcome?;
        if !verified {
            return Err(io::Error::other(format!(
                "后态待核（{verify_reason}），请先核对现场且勿自动重试 · {result}"
            )));
        }
        if old.intent.action == WorktreeRemove {
            let target_wt = Path::new(old.intent.parameter.trim());
            match self.release_managed_binding_for_removed_path(
                co,
                target_wt,
                plan.operation,
                old.digest.clone(),
            ) {
                Ok(Some(req_id)) => {
                    return Ok((
                        format!(
                            "{result} · 已同步解除需求 {req_id} 的失效受管绑定（保留本地分支）"
                        ),
                        h,
                    ));
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[gitspace] Git 移除工作树后同步解除受管绑定失败 · {e}");
                }
            }
        }
        Ok((result, h))
    }
}

/// 命令退出为零仍须核对目标引用、索引冲突与不应变化的当前分支。
fn verify_after(
    root: &Path,
    before: &History,
    h: &History,
    p: &GitPreview,
    pull_strategy: PullStrategy,
) -> io::Result<bool> {
    let name = &p.intent.parameter;
    let target = p.target.as_ref();
    let same = h.head == before.head && h.oid == before.oid;
    let find = |key: &str| {
        h.refs
            .iter()
            .find(|r| r.name == format!("refs/{key}/{name}"))
            .map(|r| &r.oid)
    };
    let stash = |v: &History| v.stashes.iter().filter(|s| Some(&s.oid) == target).count();
    let clean = h.status.changes.is_empty();
    Ok(match p.intent.action {
        Stage => {
            same && h
                .status
                .changes
                .iter()
                .any(|c| c.path == Path::new(name) && c.side == Side::Index)
        }
        Unstage => {
            same && !h
                .status
                .changes
                .iter()
                .any(|c| c.path == Path::new(name) && c.side == Side::Index)
        }
        StageAll => {
            same && !h
                .status
                .changes
                .iter()
                .any(|c| matches!(c.side, Side::Working | Side::New))
        }
        UnstageAll => same && !h.status.changes.iter().any(|c| c.side == Side::Index),
        DiscardFile => {
            same && !h
                .status
                .changes
                .iter()
                .any(|c| c.path == Path::new(name) && matches!(c.side, Side::Working | Side::New))
        }
        CommitIndex => {
            let head_commit = h
                .commits
                .iter()
                .find(|c| Some(&c.oid) == h.oid.as_ref())
                .cloned()
                .or_else(|| {
                    h.oid.as_ref().and_then(|id| {
                        gitspace_git::history::read_single_commit(root, id)
                            .ok()
                            .flatten()
                    })
                });
            // 允许 `commit-msg` 钩子规范化改写提交标题，以父链与干净暂存区作为强校验依据。
            h.head == before.head
                && h.oid != before.oid
                && !h.status.changes.iter().any(|c| c.side == Side::Index)
                && head_commit.is_some_and(|c| c.parents.as_slice() == before.oid.as_slice())
        }
        AmendCommit => {
            let old_commit = before
                .commits
                .iter()
                .find(|c| Some(&c.oid) == before.oid.as_ref())
                .cloned()
                .or_else(|| {
                    before.oid.as_ref().and_then(|id| {
                        gitspace_git::history::read_single_commit(root, id)
                            .ok()
                            .flatten()
                    })
                });
            let head_commit = h
                .commits
                .iter()
                .find(|c| Some(&c.oid) == h.oid.as_ref())
                .cloned()
                .or_else(|| {
                    h.oid.as_ref().and_then(|id| {
                        gitspace_git::history::read_single_commit(root, id)
                            .ok()
                            .flatten()
                    })
                });
            h.head == before.head
                && !h.status.changes.iter().any(|c| c.side == Side::Index)
                && head_commit
                    .is_some_and(|c| old_commit.is_some_and(|old| c.parents == old.parents))
        }
        NewBranch => same && find("heads") == target,
        DeleteBranch => same && find("heads").is_none(),
        CreateTag => same && find("tags") == target,
        DeleteTag => same && find("tags").is_none(),
        Switch => matches!(&h.head,Head::Branch(s) if s==name) && h.oid.as_ref() == target && clean,
        ResetSoft | ResetMixed | ResetHard => {
            h.head == before.head
                && h.oid.as_ref() == target
                && (p.intent.action != ResetHard || clean)
        }
        Pull => {
            if h.head != before.head || !clean {
                false
            } else {
                let remote_oid = h
                    .status
                    .upstream
                    .as_deref()
                    .and_then(|up| {
                        h.refs
                            .iter()
                            .find(|r| r.name == format!("refs/remotes/{up}"))
                            .map(|r| &r.oid)
                    })
                    .or(target);
                let includes_remote = match (remote_oid, h.oid.as_ref()) {
                    (Some(rem), Some(tip)) => gitspace_git::history::ancestor(root, rem, tip)?,
                    _ => false,
                };
                let advanced_ok = if pull_strategy == PullStrategy::Rebase {
                    // 变基拉取会重放本地提交生成新 OID，不再要求旧本地 HEAD 是新 HEAD 的祖先。
                    true
                } else {
                    match (before.oid.as_ref(), h.oid.as_ref()) {
                        (Some(old_oid), Some(new_oid)) => {
                            gitspace_git::history::ancestor(root, old_oid, new_oid)?
                        }
                        _ => true,
                    }
                };
                includes_remote && advanced_ok
            }
        }
        Merge => {
            h.head == before.head
                && clean
                && match (target, h.oid.as_ref()) {
                    (Some(base), Some(tip)) => gitspace_git::history::ancestor(root, base, tip)?,
                    _ => false,
                }
        }
        Pick => {
            h.head == before.head
                && h.oid != before.oid
                && h.status.operation.is_none()
                && !h
                    .status
                    .changes
                    .iter()
                    .any(|c| matches!(c.side, Side::Index | Side::Conflict))
        }
        Revert | Rebase => h.head == before.head && h.oid != before.oid && clean,
        DropCommit => {
            h.head == before.head
                && h.oid != before.oid
                && clean
                && match (target, h.oid.as_ref()) {
                    (Some(dropped), Some(tip)) => {
                        !gitspace_git::history::ancestor(root, dropped, tip)?
                    }
                    _ => false,
                }
        }
        Fetch | Push => same,
        ApplyStash => same && h.stashes == before.stashes && !clean,
        PopStash | DropStash => same && stash(h) + 1 == stash(before),
        SaveStash => same && h.stashes.first() != before.stashes.first(),
        WorktreeAdd => same && h.occupied.len() >= before.occupied.len(),
        WorktreeRemove => {
            let target_path = Path::new(name.trim());
            let target_canon = target_path.canonicalize().ok();
            same && !h.occupied.iter().any(|o| {
                o.path == target_path
                    || o.path.to_string_lossy() == name.trim()
                    || (target_canon.is_some() && o.path.canonicalize().ok() == target_canon)
            })
        }
        WorktreePrune => same && h.occupied.len() <= before.occupied.len(),
    })
}

impl LocalWorkspace {
    /// 操作归属登记文件路径（按检出分片存于应用数据目录，避免多仓并发覆盖，绝不写入仓库或 `.git`）。
    fn provenance_path(&self, co: &CheckoutIdentity) -> PathBuf {
        let key = Fingerprint::of(&canonical_git_dir(&co.git_dir))
            .map(|fp| fp.0)
            .unwrap_or_else(|_| "default".to_owned());
        self.registry
            .folder(co.repo.workspace)
            .join(format!("git-op-provenance-{key}.json"))
    }

    /// 登记本检出由 GitSpace 发起或用户接管的进行中操作归属（兼容历史字段）。
    fn record_op_provenance_entry(
        &self,
        co: &CheckoutIdentity,
        operation_key: &str,
        kind: Option<gitspace_domain::history::GitOperationKind>,
        head_oid: Option<&str>,
        source_oid: Option<&str>,
        taken_over: bool,
    ) -> io::Result<()> {
        let path = self.provenance_path(co);
        let mut file = match read_json::<OpProvenanceFile>(&path) {
            Ok(v) if v.schema_version == 1 => v,
            Ok(_) | Err(_) => OpProvenanceFile {
                schema_version: 1,
                entries: BTreeMap::new(),
            },
        };
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        file.entries.insert(
            canonical_git_dir(&co.git_dir),
            OpProvenanceEntry {
                operation: operation_key.to_owned(),
                kind,
                head_oid: head_oid.map(str::to_owned),
                source_oid: source_oid.map(str::to_owned),
                taken_over,
                started_at,
            },
        );
        write_json(&path, &file, true)
    }

    /// 供单测兼容登记本检出操作归属。
    #[cfg(test)]
    fn record_op_provenance(&self, co: &CheckoutIdentity, action_label: &str) -> io::Result<()> {
        let kind = gitspace_domain::history::GitOperationKind::from_legacy_label(action_label);
        self.record_op_provenance_entry(co, action_label, kind, None, None, false)
    }

    /// 读取本检出当前记录的操作归属条目。
    fn provenance_entry(&self, co: &CheckoutIdentity) -> Option<OpProvenanceEntry> {
        let path = self.provenance_path(co);
        let file = read_json::<OpProvenanceFile>(&path).ok()?;
        if file.schema_version != 1 {
            return None;
        }
        let key = canonical_git_dir(&co.git_dir);
        file.entries.get(&key).cloned()
    }

    /// 清理本检出已结束的进行中操作归属登记（静默容错）。
    fn clear_op_provenance(&self, co: &CheckoutIdentity) {
        let path = self.provenance_path(co);
        let Ok(mut file) = read_json::<OpProvenanceFile>(&path) else {
            return;
        };
        if file.schema_version != 1 {
            return;
        }
        let key = canonical_git_dir(&co.git_dir);
        if file.entries.remove(&key).is_some() {
            let _ = write_json(&path, &file, true);
        }
    }

    /// 核对当前检测到的进行中操作类型是否归属 GitSpace 或已由用户确认接管（锁文件恒返回 `false`）。
    pub(crate) fn is_op_kind_owned_by_gitspace(
        &self,
        co: &CheckoutIdentity,
        active_kind: gitspace_domain::history::GitOperationKind,
    ) -> bool {
        self.provenance_entry(co)
            .is_some_and(|entry| compatible_provenance(&co.git_dir, &entry, active_kind))
    }

    /// 核对当前检测到的进行中操作状态标签是否确由 GitSpace 发起（`index.lock` 恒视为外部占用）。
    pub(crate) fn is_op_owned_by_gitspace(&self, co: &CheckoutIdentity, active_op: &str) -> bool {
        if active_op == "索引被锁定" {
            return false;
        }
        let Some(kind) = gitspace_domain::history::GitOperationKind::from_legacy_label(active_op)
        else {
            return false;
        };
        self.is_op_kind_owned_by_gitspace(co, kind)
    }

    /// 按归属记录为 `Status` 标注 `operation_external` 与 `taken_over`（存在锁文件时绝不清理归属记录）。
    pub(crate) fn annotate_operation_ownership(
        &self,
        co: &CheckoutIdentity,
        status: &mut gitspace_domain::history::Status,
    ) {
        let has_lock = status
            .operation_detail
            .as_ref()
            .and_then(|d| d.lock.as_ref())
            .is_some()
            || status.operation.as_deref() == Some("索引被锁定");
        if let Some(kind) = status.operation_kind {
            if has_lock {
                status.operation_external = true;
                return;
            }
            if let Some(entry) = self.provenance_entry(co)
                && compatible_provenance(&co.git_dir, &entry, kind)
            {
                status.operation_external = false;
                if let Some(detail) = status.operation_detail.as_mut() {
                    detail.taken_over = entry.taken_over;
                }
            } else {
                status.operation_external = true;
            }
            return;
        }
        if has_lock {
            status.operation_external = true;
            return;
        }
        match status.operation.as_deref() {
            None => {
                self.clear_op_provenance(co);
                status.operation_external = false;
            }
            Some(op) => {
                status.operation_external = !self.is_op_owned_by_gitspace(co, op);
            }
        }
    }

    /// 解析当前检出所属物理仓主登记的相对路径名与活动策略。
    fn checkout_policy_context(
        &self,
        co: &CheckoutIdentity,
    ) -> io::Result<(String, gitspace_domain::policy::Policy)> {
        let entry = self.catalog.find(co.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("所选仓尚未在本区登记"))?;
        let primary_name = primary_co
            .relative_path
            .to_str()
            .ok_or_else(|| io::Error::other("仓名无法表示"))?
            .to_owned();
        let active_policy = self
            .registry
            .inputs(co.repo.workspace, Source::Active)?
            .active;
        Ok((primary_name, active_policy))
    }

    /// 冲突写入锁前安全守卫：活动区、人工验收保护与 `git.actions` 策略校验。
    fn check_conflict_write_policy(&self, co: &CheckoutIdentity) -> io::Result<()> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止改写冲突文件",
            ));
        }
        let (primary_name, active_policy) = self.checkout_policy_context(co)?;
        active_policy
            .allows_git_action(&primary_name, Stage)
            .map_err(io::Error::other)?;
        Ok(())
    }

    /// 冲突写入锁内归属守卫：必须在持有 `repo_lock` 后核对外部锁与进行中操作归属。
    fn check_conflict_op_ownership(&self, co: &CheckoutIdentity) -> io::Result<()> {
        let root = self.checkout_root(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理",
                lock.file_name
            )));
        }
        if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
            && !self.is_op_kind_owned_by_gitspace(co, kind)
        {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先在变更页确认接管或在原外部工具中处理",
                kind.label()
            )));
        }
        Ok(())
    }

    /// 读取指定检出目录的最新工作区状态（仅执行轻量 `status`，不重载提交历史）。
    pub fn read_checkout_status(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
    ) -> io::Result<gitspace_domain::history::Status> {
        let root = self.checkout_root(co)?;
        let mut status = gitspace_git::history::read_status(&root, &co.git_dir)?;
        self.annotate_operation_ownership(co, &mut status);
        Ok(status)
    }

    /// 轻量快速路径执行整文件或全量暂存/取消暂存，仅核对权限/保护/锁并返回最新 `status`。
    pub fn quick_index_action(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        has_head: bool,
        op: QuickIndexOp,
    ) -> io::Result<QuickIndexResult> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前区与仓库不符"));
        }
        let root = self.checkout_root(co)?;
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other("本区人工验收保护中"));
        }
        let entry = self.catalog.find(co.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("所选仓尚未在本区登记"))?;
        let primary_name = primary_co
            .relative_path
            .to_str()
            .ok_or_else(|| io::Error::other("仓名无法表示"))?;
        let policy_action = match &op {
            QuickIndexOp::StageFile(_)
            | QuickIndexOp::StagePaths(_)
            | QuickIndexOp::StageSelection { .. } => Stage,
            QuickIndexOp::UnstageFile(_)
            | QuickIndexOp::UnstagePaths(_)
            | QuickIndexOp::UnstageSelection { .. } => Unstage,
            QuickIndexOp::StageAll => StageAll,
            QuickIndexOp::UnstageAll => UnstageAll,
            QuickIndexOp::DiscardTrackedPaths(_)
            | QuickIndexOp::DeleteUntrackedPaths(_)
            | QuickIndexOp::DiscardSelection { .. } => DiscardFile,
            QuickIndexOp::IgnorePath(_) => Stage,
        };
        let active_policy = self
            .registry
            .inputs(co.repo.workspace, Source::Active)?
            .active;
        active_policy
            .allows_git_action(primary_name, policy_action)
            .map_err(io::Error::other)?;
        let journal = self.journal(&primary_co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
        {
            return Err(io::Error::other(
                "当前或目标分支存在进行中任务或绑定，请核对后再操作",
            ));
        }
        // 受管需求任务树下，已纳入审阅确认锁定的文件不得经快速索引路径被绕过改写。
        let co_git_canon = canonical_git_dir(&co.git_dir);
        if let Some(binding) = journal
            .bindings
            .iter()
            .find(|b| canonical_git_dir(&b.checkout.git_dir) == co_git_canon)
            && let Some(task) = &binding.owner
        {
            let book = <Self as ReviewPort>::book(self, task)?;
            if !book.accepted.is_empty() {
                let mut protected_paths: BTreeSet<&Path> = BTreeSet::new();
                for c in &book.accepted {
                    protected_paths.insert(c.path.as_path());
                    if let Some(prev) = &c.previous {
                        protected_paths.insert(prev.as_path());
                    }
                }
                let blocked = match &op {
                    QuickIndexOp::StageAll | QuickIndexOp::UnstageAll => {
                        !protected_paths.is_empty()
                    }
                    QuickIndexOp::StageFile(c)
                    | QuickIndexOp::UnstageFile(c)
                    | QuickIndexOp::StageSelection { change: c, .. }
                    | QuickIndexOp::UnstageSelection { change: c, .. }
                    | QuickIndexOp::DiscardSelection { change: c, .. } => {
                        protected_paths.contains(c.path.as_path())
                            || c.previous
                                .as_deref()
                                .is_some_and(|p| protected_paths.contains(p))
                    }
                    QuickIndexOp::StagePaths(ps)
                    | QuickIndexOp::UnstagePaths(ps)
                    | QuickIndexOp::DiscardTrackedPaths(ps)
                    | QuickIndexOp::DeleteUntrackedPaths(ps) => {
                        ps.iter().any(|p| protected_paths.contains(p.as_path()))
                    }
                    QuickIndexOp::IgnorePath(_) => false,
                };
                if blocked {
                    return Err(io::Error::other(
                        "目标文件已纳入需求审阅锁定，请在需求审阅视图中核对变更",
                    ));
                }
            }
        }
        let _repo = self.repo_lock(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），已阻止执行索引变更",
                lock.file_name
            )));
        }
        let active_kind = gitspace_git::history::active_operation_kind(&co.git_dir)?;
        if let Some(kind) = active_kind
            && !self.is_op_kind_owned_by_gitspace(co, kind)
        {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先确认接管后再执行索引变更",
                kind.label()
            )));
        }
        let active_op = active_kind.map(|k| k.label().to_owned());
        let is_partial = matches!(
            &op,
            QuickIndexOp::StageSelection { .. }
                | QuickIndexOp::UnstageSelection { .. }
                | QuickIndexOp::DiscardSelection { .. }
        );
        if is_partial {
            if let Some(op_name) = active_op.as_deref() {
                return Err(io::Error::other(format!(
                    "仓库正处于 {op_name} 中，暂不支持局部暂存、取消暂存或丢弃"
                )));
            }
            let target_change = match &op {
                QuickIndexOp::StageSelection { change, .. }
                | QuickIndexOp::UnstageSelection { change, .. }
                | QuickIndexOp::DiscardSelection { change, .. } => Some(change),
                _ => None,
            };
            if target_change.is_some_and(|c| c.side == Side::Conflict) {
                return Err(io::Error::other(
                    "存在未解决的代码冲突，请先使用冲突解决工具处理并标记已解决",
                ));
            }
        }
        let is_destructive = matches!(
            &op,
            QuickIndexOp::DiscardTrackedPaths(_)
                | QuickIndexOp::DeleteUntrackedPaths(_)
                | QuickIndexOp::DiscardSelection { .. }
        );
        let audit_info = if is_destructive {
            let status_before = gitspace_git::history::read_status(&root, &co.git_dir)?;
            let before_stamp = Stamp::capture_quick(&root, &co.git_dir, &status_before)?;
            let operation = Uuid::new_v4();
            let co_fp = Fingerprint::of(co)?;
            let file = self
                .registry
                .folder(co.repo.workspace)
                .join(format!("action-{}-{operation}.json", co_fp.0));
            let plan_fp = match &op {
                QuickIndexOp::DiscardTrackedPaths(ps) | QuickIndexOp::DeleteUntrackedPaths(ps) => {
                    Fingerprint::of(&(DiscardFile.key(), ps.as_slice()))?
                }
                QuickIndexOp::DiscardSelection {
                    change, selection, ..
                } => Fingerprint::of(&(DiscardFile.key(), &change.path, selection))?,
                _ => Fingerprint::of(&DiscardFile.key())?,
            };
            let receipt = Receipt {
                checkout: co_fp,
                operation,
                action: DiscardFile.key().into(),
                before: before_stamp,
                after: None,
                plan: plan_fp,
                target: None,
                started: SystemTime::now(),
                state: "started".into(),
            };
            write_json(&file, &receipt, false)?;
            Some((file, receipt))
        } else {
            None
        };
        let op_result: io::Result<(gitspace_domain::history::Status, String)> = (|| match &op {
            QuickIndexOp::StageFile(c) => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, Stage, Some(c))?,
                format!("已暂存 {}", c.path.display()),
            )),
            QuickIndexOp::UnstageFile(c) => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, Unstage, Some(c))?,
                format!("已取消暂存 {}", c.path.display()),
            )),
            QuickIndexOp::StageAll => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, StageAll, None)?,
                "已全部暂存".to_owned(),
            )),
            QuickIndexOp::UnstageAll => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, UnstageAll, None)?,
                "已全部取消暂存".to_owned(),
            )),
            QuickIndexOp::StagePaths(paths) => Ok((
                actions::quick_index_paths(&root, &co.git_dir, has_head, Stage, paths)?,
                format!("已暂存 {} 个文件", paths.len()),
            )),
            QuickIndexOp::UnstagePaths(paths) => Ok((
                actions::quick_index_paths(&root, &co.git_dir, has_head, Unstage, paths)?,
                format!("已取消暂存 {} 个文件", paths.len()),
            )),
            QuickIndexOp::DiscardTrackedPaths(paths) => Ok((
                actions::quick_index_paths(&root, &co.git_dir, has_head, DiscardFile, paths)?,
                format!("已丢弃 {} 个文件的修改", paths.len()),
            )),
            QuickIndexOp::DeleteUntrackedPaths(paths) => Ok((
                actions::delete_untracked_paths(&root, &co.git_dir, paths)?,
                format!("已删除 {} 个未跟踪文件", paths.len()),
            )),
            QuickIndexOp::IgnorePath(path) => Ok((
                actions::append_gitignore(&root, &co.git_dir, path)?,
                format!("已添加到 .gitignore · {}", path.display()),
            )),
            QuickIndexOp::StageSelection {
                change,
                selection,
                evidence,
            } => {
                let sides = self.checkout_sides(co, None, change)?;
                if !gitspace_domain::review::can_stage_parts(change, sides.ordinary) {
                    return Err(io::Error::other("此变更仅允许整文件暂存"));
                }
                let cmp = Comparison::text(&sides.left, &sides.right)
                    .ok_or_else(|| io::Error::other("无法安全切分该文件的文本差异"))?;
                if sides.identity(Some(&cmp))? != *evidence {
                    return Err(io::Error::other("文件在查看后已变化，请刷新后再试"));
                }
                let bytes = cmp.stage(selection).map_err(io::Error::other)?;
                if bytes == sides.left {
                    return Err(io::Error::other("选区未形成有效暂存变化"));
                }
                self.publish_index(co, change, Some(&bytes), None, || {
                    if gitspace_git::history::active_operation(&co.git_dir)?.as_deref()
                        != Some("索引被锁定")
                    {
                        return Err(io::Error::other("索引锁已失效或存在未结束的 Git 操作"));
                    }
                    let cur_sides = self.checkout_sides(co, None, change)?;
                    let cur_cmp = Comparison::text(&cur_sides.left, &cur_sides.right)
                        .ok_or_else(|| io::Error::other("锁内无法安全切分该文件的文本差异"))?;
                    if cur_sides.identity(Some(&cur_cmp))? != *evidence {
                        return Err(io::Error::other(
                            "锁内核对发现文件已变化，原索引保留，请刷新后再试",
                        ));
                    }
                    Ok(())
                })?;
                let next = gitspace_git::history::read_status(&root, &co.git_dir)?;
                let msg = match selection {
                    Selection::Hunk(id) => format!("已暂存 {} · 块 {id}", change.path.display()),
                    Selection::Lines(rows) => {
                        format!("已暂存 {} · {} 行", change.path.display(), rows.len())
                    }
                    Selection::File => format!("已暂存 {}", change.path.display()),
                };
                Ok((next, msg))
            }
            QuickIndexOp::UnstageSelection {
                change,
                selection,
                evidence,
            } => {
                let head_oid = gitspace_git::inspect_checkout_brief(&root)?.0;
                let sides = self.checkout_sides(co, head_oid.as_ref(), change)?;
                if !gitspace_domain::review::can_unstage_parts(change, sides.ordinary) {
                    return Err(io::Error::other("此变更仅允许整文件取消暂存"));
                }
                let cmp = Comparison::text(&sides.left, &sides.right)
                    .ok_or_else(|| io::Error::other("无法安全切分该文件的文本差异"))?;
                if sides.identity(Some(&cmp))? != *evidence {
                    return Err(io::Error::other("文件在查看后已变化，请刷新后再试"));
                }
                let bytes = cmp.unstage(selection).map_err(io::Error::other)?;
                if bytes == sides.right {
                    return Err(io::Error::other("选区未形成有效取消暂存变化"));
                }
                self.publish_index_unstage_partial(co, change, &bytes, || {
                    if gitspace_git::history::active_operation(&co.git_dir)?.as_deref()
                        != Some("索引被锁定")
                    {
                        return Err(io::Error::other("索引锁已失效或存在未结束的 Git 操作"));
                    }
                    let cur_head = gitspace_git::inspect_checkout_brief(&root)?.0;
                    if cur_head != head_oid {
                        return Err(io::Error::other(
                            "锁内核对发现 HEAD 已变化，原索引保留，请刷新后再试",
                        ));
                    }
                    let cur_sides = self.checkout_sides(co, cur_head.as_ref(), change)?;
                    let cur_cmp = Comparison::text(&cur_sides.left, &cur_sides.right)
                        .ok_or_else(|| io::Error::other("锁内无法安全切分该文件的文本差异"))?;
                    if cur_sides.identity(Some(&cur_cmp))? != *evidence {
                        return Err(io::Error::other(
                            "锁内核对发现文件已变化，原索引保留，请刷新后再试",
                        ));
                    }
                    Ok(())
                })?;
                let next = gitspace_git::history::read_status(&root, &co.git_dir)?;
                let msg = match selection {
                    Selection::Hunk(id) => {
                        format!("已取消暂存 {} · 块 {id}", change.path.display())
                    }
                    Selection::Lines(rows) => {
                        format!("已取消暂存 {} · {} 行", change.path.display(), rows.len())
                    }
                    Selection::File => format!("已取消暂存 {}", change.path.display()),
                };
                Ok((next, msg))
            }
            QuickIndexOp::DiscardSelection {
                change,
                selection,
                evidence,
            } => {
                if !gitspace_domain::history::work_path(&change.path) {
                    return Err(io::Error::other("文件路径越过工作树"));
                }
                let sides = self.checkout_sides(co, None, change)?;
                if !gitspace_domain::review::can_discard_parts(change, sides.ordinary) {
                    return Err(io::Error::other("此变更仅允许整文件丢弃"));
                }
                let cmp = Comparison::text(&sides.left, &sides.right)
                    .ok_or_else(|| io::Error::other("无法安全切分该文件的文本差异"))?;
                if sides.identity(Some(&cmp))? != *evidence {
                    return Err(io::Error::other("文件在查看后已变化，请刷新后再试"));
                }
                let bytes = cmp.discard(selection).map_err(io::Error::other)?;
                if bytes == sides.right {
                    return Err(io::Error::other("选区未形成有效丢弃变化"));
                }
                let full = root.join(&change.path);
                let meta = std::fs::symlink_metadata(&full)?;
                if !meta.is_file() || full.canonicalize()? != full {
                    return Err(io::Error::other("目标不是安全的工作区普通文件"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(io::Error::other("拒绝覆盖存在硬链接的文件"));
                    }
                }
                let perms = meta.permissions();
                let parent = full
                    .parent()
                    .ok_or_else(|| io::Error::other("缺少目标父目录"))?;
                let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
                tmp.write_all(&bytes)?;
                tmp.as_file().set_permissions(perms)?;
                tmp.as_file().sync_all()?;
                if super::review::working(&root, &change.path)?.0 != sides.right {
                    return Err(io::Error::other("写盘前文件已被外部修改，已放弃丢弃"));
                }
                tmp.persist(&full).map_err(|e| e.error)?;
                #[cfg(unix)]
                std::fs::File::open(parent)?.sync_all()?;
                let next = gitspace_git::history::read_status(&root, &co.git_dir)?;
                let msg = match selection {
                    Selection::Hunk(id) => format!("已丢弃 {} · 块 {id}", change.path.display()),
                    Selection::Lines(rows) => {
                        format!("已丢弃 {} · {} 行", change.path.display(), rows.len())
                    }
                    Selection::File => format!("已丢弃 {}", change.path.display()),
                };
                Ok((next, msg))
            }
        })();
        let (mut status, message) = match op_result {
            Ok(ok) => ok,
            Err(err) => {
                if let Some((file, mut receipt)) = audit_info {
                    receipt.after = gitspace_git::history::read_status(&root, &co.git_dir)
                        .ok()
                        .and_then(|st| Stamp::capture_quick(&root, &co.git_dir, &st).ok());
                    receipt.state = "failed".into();
                    let _ = write_json(&file, &receipt, true);
                }
                return Err(err);
            }
        };
        if let Some((file, mut receipt)) = audit_info {
            let after_stamp = Stamp::capture_quick(&root, &co.git_dir, &status)?;
            receipt.after = Some(after_stamp);
            receipt.state = "verified".into();
            write_json(&file, &receipt, true)?;
        }
        self.annotate_operation_ownership(co, &mut status);
        Ok(QuickIndexResult { status, message })
    }

    /// 读取独立主仓中某个未合并文件的当前工作区文本（用于手工冲突编辑）。
    pub fn read_conflict_file(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
    ) -> io::Result<String> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        let root = self.checkout_root(co)?;
        let full = root.join(rel_path);
        let meta = std::fs::symlink_metadata(&full)?;
        if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
            return Err(io::Error::other("冲突文件非普通文件或超过 2 MiB"));
        }
        std::fs::read_to_string(&full)
    }

    /// 读取未合并文件的三阶段快照（Base / Ours / Theirs）与工作区文本，区分缺失（已删除）与二进制/超限。
    pub fn read_conflict_three_way(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
    ) -> io::Result<ConflictThreeWay> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        let root = self.checkout_root(co)?;
        let stages = review::unmerged(&root, rel_path)?;
        let has_base = stages[0].is_some();
        let has_ours = stages[1].is_some();
        let has_theirs = stages[2].is_some();
        let mut oids = Vec::new();
        for b in stages.iter().flatten() {
            oids.push(&b.oid);
        }
        let max_bytes = 2 * 1024 * 1024;
        let fetched = if oids.is_empty() {
            Vec::new()
        } else {
            review::read_blobs_batch(&root, &oids, max_bytes, None)?
        };
        let mut iter = fetched.into_iter();
        let mut binary_or_oversize = false;
        let decode_stage = |present: bool, next: Option<Option<Vec<u8>>>, bin: &mut bool| {
            if !present {
                return None;
            }
            match next.flatten() {
                None => {
                    *bin = true;
                    None
                }
                Some(bytes) => {
                    if bytes.contains(&0) {
                        *bin = true;
                        return None;
                    }
                    match String::from_utf8(bytes) {
                        Ok(text) => Some(text),
                        Err(_) => {
                            *bin = true;
                            None
                        }
                    }
                }
            }
        };
        let base = decode_stage(
            has_base,
            has_base.then(|| iter.next()).flatten(),
            &mut binary_or_oversize,
        );
        let ours = decode_stage(
            has_ours,
            has_ours.then(|| iter.next()).flatten(),
            &mut binary_or_oversize,
        );
        let theirs = decode_stage(
            has_theirs,
            has_theirs.then(|| iter.next()).flatten(),
            &mut binary_or_oversize,
        );

        let full = root.join(rel_path);
        let working = match std::fs::symlink_metadata(&full) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
            Ok(meta) => {
                if !meta.is_file() || meta.len() > max_bytes {
                    binary_or_oversize = true;
                    None
                } else {
                    let bytes = std::fs::read(&full)?;
                    if bytes.contains(&0) {
                        binary_or_oversize = true;
                        None
                    } else {
                        match String::from_utf8(bytes) {
                            Ok(text) => Some(text),
                            Err(_) => {
                                binary_or_oversize = true;
                                None
                            }
                        }
                    }
                }
            }
        };
        Ok(ConflictThreeWay {
            working,
            base,
            ours,
            theirs,
            has_base,
            has_ours,
            has_theirs,
            binary_or_oversize,
        })
    }

    /// 写入手工编辑后的冲突文件（原子替换并校验策略/保护/归属），并可选校验无残留冲突标记后暂存标记为已解决。
    pub fn save_conflict_file(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        content: &str,
        mark_resolved: bool,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        if content.len() > 2 * 1024 * 1024 {
            return Err(io::Error::other("内容超过 2 MiB 上限"));
        }
        self.check_conflict_write_policy(co)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        self.check_conflict_op_ownership(co)?;
        let stages = review::unmerged(&root, rel_path)?;
        if !stages.iter().any(Option::is_some) {
            return Err(io::Error::other("目标文件当前不是未合并冲突条目"));
        }
        let root_canon = root.canonicalize()?;
        let full = root.join(rel_path);
        let (target_path, perms) = match std::fs::symlink_metadata(&full) {
            Ok(meta) => {
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err(io::Error::other("目标不是普通文件"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(io::Error::other("拒绝覆盖存在硬链接的冲突文件"));
                    }
                }
                let canon = full.canonicalize()?;
                if !canon.starts_with(&root_canon) {
                    return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                }
                (canon, Some(meta.permissions()))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = full
                    .parent()
                    .ok_or_else(|| io::Error::other("无法定位冲突文件父目录"))?;
                let mut cur = Some(parent);
                while let Some(dir) = cur {
                    if !dir.starts_with(&root) {
                        return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                    }
                    if dir == root {
                        break;
                    }
                    match std::fs::symlink_metadata(dir) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                return Err(io::Error::other("冲突文件父目录包含符号链接"));
                            }
                            let canon = dir.canonicalize()?;
                            if !canon.starts_with(&root_canon) {
                                return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                            }
                            break;
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            cur = dir.parent();
                        }
                        Err(err) => return Err(err),
                    }
                }
                std::fs::create_dir_all(parent)?;
                let parent_canon = parent.canonicalize()?;
                if !parent_canon.starts_with(&root_canon) {
                    return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                }
                let name = full
                    .file_name()
                    .ok_or_else(|| io::Error::other("冲突文件名为空"))?;
                #[cfg(unix)]
                let new_perms = {
                    use std::os::unix::fs::PermissionsExt;
                    let stage_mode = stages[1]
                        .as_ref()
                        .or(stages[2].as_ref())
                        .map(|b| b.mode.as_str());
                    let mode = if stage_mode == Some("100755") {
                        0o755
                    } else {
                        0o644
                    };
                    Some(std::fs::Permissions::from_mode(mode))
                };
                #[cfg(not(unix))]
                let new_perms = None;
                (parent_canon.join(name), new_perms)
            }
            Err(e) => return Err(e),
        };
        let parent = target_path
            .parent()
            .ok_or_else(|| io::Error::other("无法定位冲突文件父目录"))?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        if let Some(p) = perms {
            tmp.as_file().set_permissions(p)?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist(&target_path).map_err(|e| e.error)?;
        if mark_resolved {
            actions::resolve_conflict(&root, rel_path, "mark")?;
        }
        Ok(())
    }

    /// 删除/修改冲突中一键删除文件并标记已解决（含策略/保护/归属守卫）。
    pub fn resolve_conflict_delete(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        self.check_conflict_write_policy(co)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        self.check_conflict_op_ownership(co)?;
        actions::resolve_conflict(&root, rel_path, "delete")
    }

    /// 采用冲突文件的当前侧或对方侧并暂存标记已解决（含策略/保护/归属守卫）。
    pub fn resolve_conflict_side(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        side: &str,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        self.check_conflict_write_policy(co)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        self.check_conflict_op_ownership(co)?;
        actions::resolve_conflict(&root, rel_path, side)
    }

    /// 用户确认后安全接管外部发起但无活跃锁的未完成 Git 操作（核对操作类型、HEAD、来源提交与锁状态）。
    pub fn takeover_git_operation(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        expected_kind: gitspace_domain::history::GitOperationKind,
        expected_head: Option<&Oid>,
        expected_source: Option<&Oid>,
    ) -> io::Result<gitspace_domain::history::Status> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止接管外部 Git 操作",
            ));
        }
        let (primary_name, active_policy) = self.checkout_policy_context(co)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "检测到锁文件（{}），禁止自动删除或接管，请确认没有其他 Git 进程在运行后刷新",
                lock.file_name
            )));
        }
        let Some(actual_kind) = gitspace_git::history::active_operation_kind(&co.git_dir)? else {
            self.clear_op_provenance(co);
            let mut st = gitspace_git::history::read_status(&root, &co.git_dir)?;
            self.annotate_operation_ownership(co, &mut st);
            return Ok(st);
        };
        if !compatible_kind(expected_kind, actual_kind) {
            return Err(io::Error::other(format!(
                "外部操作类型已变化（当前为「{}」），请刷新后重新核对",
                actual_kind.label()
            )));
        }
        let mapped = operation_kind_to_git_action(&co.git_dir, actual_kind);
        active_policy
            .allows_git_action(&primary_name, mapped)
            .map_err(io::Error::other)?;
        let live_head = gitspace_git::head_status(&root)?
            .1
            .and_then(|s| Oid::parse(&s));
        if expected_head.is_some() && live_head.as_ref() != expected_head {
            return Err(io::Error::other(
                "仓库 HEAD 在预览后已发生变化，请刷新后重新核对接管",
            ));
        }
        let mut status = gitspace_git::history::read_status(&root, &co.git_dir)?;
        let live_source = status
            .operation_detail
            .as_ref()
            .and_then(|d| d.source_oid.as_ref());
        if let Some(exp_src) = expected_source
            && live_source != Some(exp_src)
        {
            return Err(io::Error::other(
                "待处理来源提交在预览后已发生变化，请刷新后重新核对接管",
            ));
        }
        self.record_op_provenance_entry(
            co,
            actual_kind.key(),
            Some(actual_kind),
            live_head.as_ref().map(Oid::as_str),
            live_source.map(Oid::as_str),
            true,
        )?;
        self.annotate_operation_ownership(co, &mut status);
        Ok(status)
    }

    /// 受控执行进行中 Git 操作的继续、保留空提交继续、跳过、放弃或保留修改并退出（强制锁检查与归属校验）。
    pub fn control_git_operation(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        action: actions::OperationAction,
        toolchain: Option<&crate::CicdToolchainConfig>,
    ) -> io::Result<String> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止变更仓库操作状态",
            ));
        }
        let (primary_name, active_policy) = self.checkout_policy_context(co)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理（GitSpace 不会自动删除锁文件）",
                lock.file_name
            )));
        }
        let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)? else {
            self.clear_op_provenance(co);
            return Ok("当前仓库已无进行中的 Git 操作".into());
        };
        if !self.is_op_kind_owned_by_gitspace(co, kind) {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先确认接管或在原外部工具中处理",
                kind.label()
            )));
        }
        if matches!(
            action,
            actions::OperationAction::Continue
                | actions::OperationAction::ContinueAllowEmpty
                | actions::OperationAction::Skip
        ) {
            let mapped = operation_kind_to_git_action(&co.git_dir, kind);
            active_policy
                .allows_git_action(&primary_name, mapped)
                .map_err(io::Error::other)?;
        }
        let extra_path = if matches!(
            action,
            actions::OperationAction::Continue
                | actions::OperationAction::ContinueAllowEmpty
                | actions::OperationAction::Skip
        ) {
            let tc = toolchain.cloned().unwrap_or_default();
            let (effective_path, _) =
                crate::cicd::build_effective_toolchain_env_for_dir(&tc, &[], Some(&root));
            Some(effective_path)
        } else {
            None
        };
        let msg = actions::control_operation(&root, &co.git_dir, action, extra_path.as_deref())?;
        if gitspace_git::history::active_operation_kind(&co.git_dir)?.is_none() {
            self.clear_op_provenance(co);
        }
        Ok(msg)
    }

    /// 先安全丢弃全部未提交变更（保留 `.gitignore` 忽略目录），再复用完整审计链路执行拉取。
    pub fn discard_all_and_pull(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
    ) -> io::Result<String> {
        self.discard_all_and_pull_with_scope(co, remote, tips, limit, FetchScope::CurrentBranch)
    }

    /// 先安全丢弃全部未提交变更（保留 `.gitignore` 忽略目录），再按指定分支同步范围执行拉取（默认变基）。
    pub fn discard_all_and_pull_with_scope(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
    ) -> io::Result<String> {
        self.discard_all_and_pull_with_options(
            co,
            remote,
            tips,
            limit,
            fetch_scope,
            PullStrategy::default(),
        )
    }

    /// 先安全丢弃全部未提交变更（保留 `.gitignore` 忽略目录），再按指定分支范围与拉取策略执行拉取。
    pub fn discard_all_and_pull_with_options(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
    ) -> io::Result<String> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        let root = self.checkout_root(co)?;
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止丢弃变更并拉取",
            ));
        }
        let entry = self.catalog.find(co.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
        let primary_name = primary_co
            .relative_path
            .to_str()
            .ok_or_else(|| io::Error::other("仓库路径无法表示为 UTF-8"))?;
        let active_policy = self
            .registry
            .inputs(co.repo.workspace, Source::Active)?
            .active;
        active_policy
            .allows_git_action(primary_name, DiscardFile)
            .map_err(|e| io::Error::other(format!("策略不允许丢弃变更：{e}")))?;
        active_policy
            .allows_git_action(primary_name, Pull)
            .map_err(|e| io::Error::other(format!("策略不允许拉取：{e}")))?;
        let journal = self.journal(&primary_co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
        {
            return Err(io::Error::other(
                "当前仓库存在进行中的任务步骤，请先核对后再丢弃变更并拉取",
            ));
        }
        // 在丢弃任何本地文件之前，先校验除「未提交变更」之外的所有拉取前置条件（游离 HEAD、远程不存在、策略限制、冲突等）。
        let pre_history = std::sync::Arc::new(self.history_tips(co, tips, limit)?);
        let pre_plan = self.prepare_action_tips_with_options(
            pre_history,
            tips.to_vec(),
            limit,
            Intent {
                action: Pull,
                parameter: remote.to_owned(),
                commit: None,
            },
            fetch_scope,
            pull_strategy,
        )?;
        let other_reasons: Vec<String> = pre_plan
            .preview()
            .reasons
            .iter()
            .filter(|r| r.as_str() != gitspace_domain::history::DIRTY_WORKTREE_REASON)
            .cloned()
            .collect();
        if !other_reasons.is_empty() {
            return Err(io::Error::other(other_reasons.join("；")));
        }
        if !gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?
            .remotes
            .iter()
            .any(|r| r == remote)
        {
            return Err(io::Error::other(format!(
                "远端「{remote}」未登记或不存在，已取消丢弃与拉取"
            )));
        }
        let discarded_count = {
            let _lock = self.registry.lock_workspace(co.repo.workspace)?;
            let _repo = self.repo_lock(co)?;
            // 仅需物理仓锁保护后续仓内丢弃操作，提前释放工作区锁。
            drop(_lock);
            let status_before = gitspace_git::history::read_status(&root, &co.git_dir)?;
            if let Some(op) = &status_before.operation {
                return Err(io::Error::other(format!(
                    "仓库正处于 {op} 中，拒绝自动丢弃变更，请先处理当前操作"
                )));
            }
            if status_before
                .changes
                .iter()
                .any(|c| c.side == Side::Conflict)
            {
                return Err(io::Error::other(
                    "仓库存在未解决冲突，拒绝自动丢弃变更，请前往「工作区变更」解决冲突",
                ));
            }
            let count = status_before.changes.len();
            let inspected =
                gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?;
            let after =
                actions::discard_all_uncommitted(&root, &co.git_dir, inspected.oid.is_some())?;
            if !after.changes.is_empty() {
                return Err(io::Error::other(format!(
                    "丢弃后仍有 {} 项未提交变更，已取消拉取，请前往「工作区变更」核对",
                    after.changes.len()
                )));
            }
            count
        };
        let fresh_history = std::sync::Arc::new(self.history_tips(co, tips, limit)?);
        let plan = self.prepare_action_tips_with_options(
            fresh_history,
            tips.to_vec(),
            limit,
            Intent {
                action: Pull,
                parameter: remote.to_owned(),
                commit: None,
            },
            fetch_scope,
            pull_strategy,
        )?;
        let pull_msg = self.execute_action(&plan)?;
        Ok(format!(
            "已丢弃 {discarded_count} 项未提交变更并完成拉取 · {pull_msg}"
        ))
    }

    /// 自动储藏当前工作区（含未跟踪文件），执行审计拉取，并在成功后尝试弹出储藏（冲突时安全保留储藏）。
    pub fn auto_stash_and_pull_with_options(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
    ) -> io::Result<String> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        let root = self.checkout_root(co)?;
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止自动储藏并拉取",
            ));
        }
        let (primary_name, active_policy) = self.checkout_policy_context(co)?;
        active_policy
            .allows_git_action(&primary_name, SaveStash)
            .map_err(|e| io::Error::other(format!("策略不允许创建储藏：{e}")))?;
        active_policy
            .allows_git_action(&primary_name, PopStash)
            .map_err(|e| io::Error::other(format!("策略不允许弹出储藏：{e}")))?;
        active_policy
            .allows_git_action(&primary_name, Pull)
            .map_err(|e| io::Error::other(format!("策略不允许拉取：{e}")))?;
        let entry = self.catalog.find(co.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
        let journal = self.journal(&primary_co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
        {
            return Err(io::Error::other(
                "当前仓库存在进行中的任务步骤，请先核对后再自动储藏并拉取",
            ));
        }
        let pre_history = std::sync::Arc::new(self.history_tips(co, tips, limit)?);
        let pre_plan = self.prepare_action_tips_with_options(
            pre_history,
            tips.to_vec(),
            limit,
            Intent {
                action: Pull,
                parameter: remote.to_owned(),
                commit: None,
            },
            fetch_scope,
            pull_strategy,
        )?;
        let other_reasons: Vec<String> = pre_plan
            .preview()
            .reasons
            .iter()
            .filter(|r| r.as_str() != gitspace_domain::history::DIRTY_WORKTREE_REASON)
            .cloned()
            .collect();
        if !other_reasons.is_empty() {
            return Err(io::Error::other(other_reasons.join("；")));
        }
        let stash_oid = {
            let _lock = self.registry.lock_workspace(co.repo.workspace)?;
            let _repo = self.repo_lock(co)?;
            // 仅需物理仓锁保护后续储藏操作，提前释放工作区锁。
            drop(_lock);
            let status_before = gitspace_git::history::read_status(&root, &co.git_dir)?;
            if let Some(op) = &status_before.operation {
                return Err(io::Error::other(format!(
                    "仓库正处于 {op} 中，拒绝自动储藏拉取"
                )));
            }
            if status_before
                .changes
                .iter()
                .any(|c| c.side == Side::Conflict)
            {
                return Err(io::Error::other(
                    "仓库存在未解决冲突，请先前往「工作区变更」解决冲突",
                ));
            }
            let created = actions::stash_push_with_oid(&root, "gitspace-autostash", true, false)?;
            let after = gitspace_git::history::read_status(&root, &co.git_dir)?;
            if !after.changes.is_empty() {
                return Err(io::Error::other(format!(
                    "自动储藏后仍有 {} 项未提交变更，已取消拉取",
                    after.changes.len()
                )));
            }
            created
        };
        let restore_hint = |err: io::Error| -> io::Error {
            if let Some(oid) = &stash_oid {
                let popped = self
                    .repo_lock(co)
                    .and_then(|_r| actions::stash_pop_by_oid(&root, oid));
                if popped.is_ok() {
                    return io::Error::other(format!("{err}（已自动恢复暂存的本地改动）"));
                }
                return io::Error::other(format!(
                    "{err}（原改动已安全保留在储藏 {} 中）",
                    oid.short()
                ));
            }
            err
        };
        let fresh_history =
            std::sync::Arc::new(self.history_tips(co, tips, limit).map_err(restore_hint)?);
        let plan = self
            .prepare_action_tips_with_options(
                fresh_history,
                tips.to_vec(),
                limit,
                Intent {
                    action: Pull,
                    parameter: remote.to_owned(),
                    commit: None,
                },
                fetch_scope,
                pull_strategy,
            )
            .map_err(restore_hint)?;
        let pull_msg = match self.execute_action(&plan) {
            Ok(msg) => msg,
            Err(err) => {
                let keep_hint = match &stash_oid {
                    Some(oid) => format!("（原改动已安全保留在储藏 {} 中）", oid.short()),
                    None => String::new(),
                };
                return Err(io::Error::other(format!("{err}{keep_hint}")));
            }
        };
        if let Some(oid) = stash_oid {
            let _repo = self.repo_lock(co)?;
            match actions::stash_pop_by_oid(&root, &oid) {
                Ok(()) => Ok(format!("已自动储藏、完成拉取并恢复本地改动 · {pull_msg}")),
                Err(e) => Ok(format!(
                    "拉取已完成，但恢复储藏 {} 时发生冲突或异常（储藏已安全保留）：{e}",
                    oid.short()
                )),
            }
        } else {
            Ok(pull_msg)
        }
    }

    /// 按严格线性单父链列出 `base..HEAD` 可用于交互式变基编排的提交（从旧到新，附是否已共享标记）。
    pub fn first_parent_rebase_commits(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        base: &Oid,
    ) -> io::Result<Vec<(Oid, String, bool)>> {
        let root = self.checkout_root(co)?;
        let head = gitspace_git::head_status(&root)?
            .1
            .and_then(|s| Oid::parse(&s))
            .ok_or_else(|| io::Error::other("当前分支尚无提交记录"))?;
        let mut out = Vec::new();
        let mut parent = base.clone();
        for c in delivery::candidates(&root, base, &head)? {
            if c.parent.as_ref() != Some(&parent) || c.paths.is_empty() {
                return Err(io::Error::other(
                    "所选范围包含合并提交、空提交或非严格线性历史，无法用于交互式变基编排",
                ));
            }
            if out.len() >= 32 {
                return Err(io::Error::other("线性提交超过 32 笔，请缩小变基基线范围"));
            }
            let shared = delivery::known_shared(&root, &c.oid)?;
            let subject = c.message.lines().next().unwrap_or("").trim().to_owned();
            parent = c.oid.clone();
            out.push((c.oid, subject, shared));
        }
        Ok(out)
    }

    /// 读取已暂存索引版本中指定文件的 1-based 目标行及其前后相邻行（供 AI 风险条目转批注锚定使用）。
    #[allow(clippy::type_complexity)]
    pub fn read_staged_line_context(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        line_1based: usize,
    ) -> io::Result<Option<(String, Option<String>, Option<String>)>> {
        if line_1based == 0 || !gitspace_domain::history::work_path(rel_path) {
            return Ok(None);
        }
        let root = self.checkout_root(co)?;
        let Some(blob) = review::blob(&root, rel_path, None)? else {
            return Ok(None);
        };
        let fetched = review::read_blobs_batch(&root, &[&blob.oid], 2 * 1024 * 1024, None)?;
        let Some(bytes) = fetched.into_iter().next().flatten() else {
            return Ok(None);
        };
        if bytes.contains(&0) {
            return Ok(None);
        }
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(None);
        };
        let lines: Vec<&str> = text.lines().collect();
        let idx = line_1based - 1;
        let Some(target) = lines.get(idx) else {
            return Ok(None);
        };
        let before = idx
            .checked_sub(1)
            .and_then(|i| lines.get(i))
            .map(|s| (*s).to_owned());
        let after = lines.get(idx + 1).map(|s| (*s).to_owned());
        Ok(Some(((*target).to_owned(), before, after)))
    }

    /// 只读预览指定储藏（`stash@{N}`）包含的文件变更列表。
    pub fn preview_stash(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        selector: &str,
    ) -> io::Result<Vec<Change>> {
        let root = self.checkout_root(co)?;
        gitspace_git::history::stash_show_stat(&root, selector)
    }

    /// 将主检出的未提交变更一键迁移至新隔离工作树（Stash → Worktree Add → Pop，失败安全回滚）。
    pub fn migrate_dirty_to_worktree(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        branch: &str,
        target_rel: &Path,
    ) -> io::Result<MigrateWorktreeResult> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if co.git_dir != co.repo.common.path {
            return Err(io::Error::other(
                "当前已位于工作树中，仅支持从主检出迁移变更",
            ));
        }
        let branch = branch.trim();
        if !gitspace_domain::policy::branch_name(branch) {
            return Err(io::Error::other("新分支名称无效"));
        }
        let raw_rel = target_rel.to_string_lossy();
        if raw_rel.ends_with('/')
            || raw_rel.ends_with("/.")
            || !gitspace_domain::history::work_path(target_rel)
        {
            return Err(io::Error::other("工作树目标相对路径无效或越界"));
        }
        let target_clean: PathBuf = target_rel.components().collect();
        if !gitspace_domain::history::work_path(&target_clean) {
            return Err(io::Error::other("工作树目标相对路径无效或越界"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止迁移未提交变更",
            ));
        }
        let (primary_name, active_policy) = self.checkout_policy_context(co)?;
        active_policy
            .allows_git_action(&primary_name, SaveStash)
            .map_err(|e| io::Error::other(format!("策略不允许创建储藏：{e}")))?;
        active_policy
            .allows_git_action(&primary_name, PopStash)
            .map_err(|e| io::Error::other(format!("策略不允许弹出储藏：{e}")))?;
        active_policy
            .allows_git_action(&primary_name, WorktreeAdd)
            .map_err(|e| io::Error::other(format!("策略不允许创建工作树：{e}")))?;
        let entry = self.catalog.find(co.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
        let journal = self.journal(&primary_co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
        {
            return Err(io::Error::other(
                "当前仓库存在进行中的任务步骤，请先核对后再迁移变更",
            ));
        }
        let ws_root = entry.root.path.clone();
        let target_abs = ws_root.join(&target_clean);
        let parent = target_abs
            .parent()
            .ok_or_else(|| io::Error::other("无法定位工作树父目录"))?;
        let root = self.checkout_root(co)?;
        let _lock = self.registry.lock_workspace(co.repo.workspace)?;
        let _repo = self.repo_lock(co)?;
        let inspected = gitspace_git::inspect_checkout(&root, true)?;
        if inspected.oid.is_none() {
            return Err(io::Error::other("主检出尚无初始提交，无法创建关联工作树"));
        }
        let status = gitspace_git::history::read_status(&root, &co.git_dir)?;
        if let Some(op) = &status.operation {
            return Err(io::Error::other(format!(
                "仓库正处于 {op} 中，请先处理后再迁移变更"
            )));
        }
        if status.changes.iter().any(|c| c.side == Side::Conflict) {
            return Err(io::Error::other("存在未解决冲突，请先解决后再迁移变更"));
        }
        if status.changes.is_empty() {
            return Err(io::Error::other("主检出当前没有需要迁移的未提交变更"));
        }
        let refs = gitspace_git::history::current_ref_oids(&root, &co.git_dir)?;
        if refs.contains_key(&format!("refs/heads/{branch}")) {
            return Err(io::Error::other(format!(
                "本地分支 {branch} 已存在，请更换分支名"
            )));
        }
        if target_abs.exists() || std::fs::symlink_metadata(&target_abs).is_ok() {
            return Err(io::Error::other(format!(
                "目标工作树目录已存在：{}",
                target_rel.display()
            )));
        }
        self.ensure_path_vacant(co.repo.workspace, &target_clean)?;
        // 路径占用核验完成后释放工作区锁，避免后续 Git 建树与迁移阻塞其他操作；物理仓锁 `_repo` 仍独占。
        drop(_lock);
        let ws_canon = ws_root.canonicalize()?;
        let mut cur = Some(parent);
        while let Some(dir) = cur {
            if !dir.starts_with(&ws_root) {
                return Err(io::Error::other("目标工作树路径超出当前工作区根目录"));
            }
            if dir == ws_root {
                break;
            }
            match std::fs::symlink_metadata(dir) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(io::Error::other("目标工作树父目录包含符号链接，已拒绝迁移"));
                    }
                    let canon = dir.canonicalize()?;
                    if !canon.starts_with(&ws_canon) {
                        return Err(io::Error::other("目标工作树路径超出当前工作区根目录"));
                    }
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    cur = dir.parent();
                }
                Err(err) => return Err(err),
            }
        }
        std::fs::create_dir_all(parent)?;
        let parent_canon = parent.canonicalize()?;
        if !parent_canon.starts_with(&ws_canon) {
            return Err(io::Error::other("目标工作树路径超出当前工作区根目录"));
        }
        let raw_stash_msg = format!("gitspace-migrate:{branch}");
        let mut msg_end = raw_stash_msg.len().min(200);
        while !raw_stash_msg.is_char_boundary(msg_end) {
            msg_end -= 1;
        }
        let stash_msg = &raw_stash_msg[..msg_end];
        let stash_oid = actions::stash_push_with_oid(&root, stash_msg, true, false)?
            .ok_or_else(|| io::Error::other("未生成待迁移的储藏快照，请刷新后重试"))?;
        if let Err(err) = actions::worktree_add_abs(&root, branch, &target_abs) {
            let _ = actions::stash_pop_by_oid(&root, &stash_oid);
            return Err(io::Error::other(format!(
                "创建新工作树失败（已尝试恢复原改动）：{err}"
            )));
        }
        let wt_git_dir = actions::resolve_git_dir(&target_abs)?;
        let new_co = CheckoutIdentity {
            repo: co.repo.clone(),
            relative_path: target_clean.clone(),
            git_dir: wt_git_dir,
        };
        let (popped_cleanly, message) = match actions::stash_pop_by_oid(&target_abs, &stash_oid) {
            Ok(()) => (
                true,
                format!(
                    "已将未提交变更迁移至新工作树 {}（分支 {branch}）",
                    target_clean.display()
                ),
            ),
            Err(e) => (
                false,
                format!(
                    "已创建新工作树 {}（分支 {branch}），但恢复储藏 {} 时有冲突或异常（储藏已保留）：{e}",
                    target_clean.display(),
                    stash_oid.short()
                ),
            ),
        };
        Ok(MigrateWorktreeResult {
            checkout: new_co,
            popped_cleanly,
            message,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 缺少后态或仍有冲突时，即便记录被标为 verified 也必须提示待核。
    #[test]
    fn recovery_requires_readback() {
        let stamp = Stamp {
            head: None,
            refs: Fingerprint::bytes(b"refs"),
            index: Fingerprint::bytes(b"index"),
            work: Fingerprint::bytes(b"work"),
            dirty: 0,
            conflict: false,
        };
        let mut record = Receipt {
            checkout: Fingerprint::bytes(b"checkout"),
            operation: Uuid::new_v4(),
            action: Fetch.key().into(),
            before: stamp.clone(),
            after: None,
            plan: Fingerprint::bytes(b"plan"),
            target: None,
            started: SystemTime::now(),
            state: "started".into(),
        };
        assert!(record.display().pending);
        record.state = "verified".into();
        assert!(record.display().pending);
        record.after = Some(Stamp {
            conflict: true,
            ..stamp.clone()
        });
        assert!(record.display().pending);
        record.after = Some(stamp);
        assert!(!record.display().pending);
    }

    /// 丢弃全部变更并拉取须清理工作区与未跟踪文件、保留忽略项并快进到远端；策略禁丢弃时必须拦截。
    #[test]
    fn discard_all_and_pull_clears_dirty_keeps_ignored_and_pulls() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = temp.path().join("origin.git");
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
            let status = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!("git {args:?} failed: {status}")));
            }
            Ok(())
        };
        std::fs::create_dir_all(&bare)?;
        run_git(&bare, &["init", "--bare", "-b", "main"])?;

        let ws_root = temp.path().join("ws");
        let repo = ws_root.join("backend");
        std::fs::create_dir_all(&repo)?;
        run_git(
            temp.path(),
            &[
                "clone",
                &bare.display().to_string(),
                &repo.display().to_string(),
            ],
        )?;
        run_git(&repo, &["checkout", "-B", "main"])?;
        std::fs::write(repo.join(".gitignore"), "ignored.log\n")?;
        std::fs::write(repo.join("app.txt"), "v1\n")?;
        run_git(&repo, &["add", ".gitignore", "app.txt"])?;
        run_git(&repo, &["commit", "-m", "v1"])?;
        run_git(&repo, &["push", "-u", "origin", "main"])?;

        // 从另一克隆推送新提交到 origin/main
        let other = temp.path().join("other");
        run_git(
            temp.path(),
            &[
                "clone",
                &bare.display().to_string(),
                &other.display().to_string(),
            ],
        )?;
        std::fs::write(other.join("app.txt"), "v2\n")?;
        run_git(&other, &["add", "app.txt"])?;
        run_git(&other, &["commit", "-m", "v2"])?;
        run_git(&other, &["push", "origin", "main"])?;

        // 在本地仓登记真实 Workspace + CheckoutIdentity
        use crate::LocalRegistry;
        use gitspace_application::{
            Catalog, Registration, WorkspaceRef,
            policy::{confirm_policy, preview_policy},
        };
        use gitspace_domain::{CheckoutIdentity, RepoKey};
        use std::path::PathBuf;

        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let git_dir = common_id.path.clone();
        let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id,
            },
            relative_path: PathBuf::from("backend"),
            git_dir,
        };
        let profile = Registration {
            workspace: WorkspaceRef {
                key: ws_key,
                root: ws_id,
                version: Uuid::new_v4(),
            },
            repositories: vec![co.clone()],
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;

        // 制造脏工作区：已修改 + 已暂存 + 未跟踪 + 忽略文件
        std::fs::write(repo.join("app.txt"), "dirty\n")?;
        std::fs::write(repo.join("staged.txt"), "staged\n")?;
        run_git(&repo, &["add", "staged.txt"])?;
        std::fs::write(repo.join("untracked.txt"), "tmp\n")?;
        std::fs::write(repo.join("ignored.log"), "keep-me\n")?;

        // 策略拒绝 DiscardFile 时必须阻止丢弃与拉取
        let denied_policy_raw =
            r#"{"schema_version":1,"workspace":{"git.actions":{"set":["fetch","pull"]}}}"#;
        std::fs::write(db.policy_path(ws_key), denied_policy_raw)?;
        let lw_denied = LocalWorkspace::new(db.clone(), catalog.clone());
        let preview = preview_policy(&db, &lw_denied, &catalog, Source::Draft)?;
        assert!(preview.can_apply());
        confirm_policy(&db, &lw_denied, preview)?;
        let Err(err) = lw_denied.discard_all_and_pull(&co, "origin", &[], 50) else {
            return Err(io::Error::other("策略禁止丢弃时必须拒绝执行"));
        };
        assert!(err.to_string().contains("策略不允许丢弃变更"));
        assert_eq!(std::fs::read_to_string(repo.join("app.txt"))?, "dirty\n");

        // 使用默认放行策略的独立登记库校验：未知远端须在丢弃前被拦截；
        // 本地裸路径远端须先完成安全丢弃（保留忽略文件），再进入 Pull 的严格远端地址校验。
        let db2 = LocalRegistry::at(temp.path().join("native-allow"));
        db2.initialize()?;
        db2.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let lw = LocalWorkspace::new(db2, catalog);
        let Err(missing_err) = lw.discard_all_and_pull(&co, "missing-remote", &[], 50) else {
            return Err(io::Error::other("未知远端应在丢弃前被拦截"));
        };
        assert!(
            missing_err.to_string().contains("已登记"),
            "unexpected missing_err: {missing_err}"
        );
        assert_eq!(std::fs::read_to_string(repo.join("app.txt"))?, "dirty\n");

        let Err(url_err) = lw.discard_all_and_pull(&co, "origin", &[], 50) else {
            return Err(io::Error::other("本地裸路径远端应由 Pull 地址校验拦截"));
        };
        assert!(
            url_err
                .to_string()
                .contains("不支持或存在风险的远端地址格式"),
            "unexpected url_err: {url_err}"
        );
        assert_eq!(std::fs::read_to_string(repo.join("app.txt"))?, "v1\n");
        assert!(!repo.join("staged.txt").exists());
        assert!(!repo.join("untracked.txt").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("ignored.log"))?,
            "keep-me\n"
        );
        Ok(())
    }

    /// 工作区存在无关未暂存修改与未跟踪文件时，拣选提交须可通过完整审计预览与后态校验。
    #[test]
    fn pick_action_succeeds_and_verifies_with_unrelated_dirty_worktree() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };

        let ws_root = temp.path().join("ws");
        let repo = ws_root.join("backend");
        std::fs::create_dir_all(&repo)?;
        run_git(&repo, &["init", "-b", "main"])?;
        std::fs::write(repo.join("base.txt"), "base\n")?;
        std::fs::write(repo.join("unrelated.txt"), "u1\n")?;
        run_git(&repo, &["add", "-A"])?;
        run_git(&repo, &["commit", "-m", "base"])?;

        run_git(&repo, &["checkout", "-b", "topic"])?;
        std::fs::write(repo.join("picked.txt"), "picked\n")?;
        run_git(&repo, &["add", "picked.txt"])?;
        run_git(&repo, &["commit", "-m", "add picked"])?;
        let pick_oid = Oid::parse(&run_git(&repo, &["rev-parse", "HEAD"])?)
            .ok_or_else(|| io::Error::other("bad oid"))?;

        run_git(&repo, &["checkout", "main"])?;
        std::fs::write(repo.join("unrelated.txt"), "u-dirty\n")?;
        std::fs::write(repo.join("note.tmp"), "untracked\n")?;

        use crate::LocalRegistry;
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey};
        use std::path::PathBuf;

        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let git_dir = common_id.path.clone();
        let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id,
            },
            relative_path: PathBuf::from("backend"),
            git_dir,
        };
        let profile = Registration {
            workspace: WorkspaceRef {
                key: ws_key,
                root: ws_id,
                version: Uuid::new_v4(),
            },
            repositories: vec![co.clone()],
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;

        let lw = LocalWorkspace::new(db, catalog);
        let shown = std::sync::Arc::new(lw.history_tips(&co, &[], 50)?);
        let plan = lw.prepare_action_tips(
            shown,
            vec![],
            50,
            Intent {
                action: Pick,
                parameter: String::new(),
                commit: Some(pick_oid),
            },
        )?;
        assert!(
            plan.preview().reasons.is_empty(),
            "unexpected blockers: {:?}",
            plan.preview().reasons
        );
        let msg = lw.execute_action(&plan)?;
        assert!(msg.contains("拣选提交"), "unexpected msg: {msg}");
        assert_eq!(
            std::fs::read_to_string(repo.join("picked.txt"))?,
            "picked\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("unrelated.txt"))?,
            "u-dirty\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("note.tmp"))?,
            "untracked\n"
        );
        Ok(())
    }

    #[test]
    fn verify_after_pull_distinguishes_rebase_and_merge_and_plan_digest() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };

        let ws_root = temp.path().join("ws");
        let bare = temp.path().join("origin.git");
        let repo = ws_root.join("app");
        std::fs::create_dir_all(&bare)?;
        std::fs::create_dir_all(&repo)?;
        run_git(&bare, &["init", "--bare", "-b", "main"])?;
        run_git(&repo, &["init", "-b", "main"])?;
        run_git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/org/app.git",
            ],
        )?;
        std::fs::write(repo.join("base.txt"), "base\n")?;
        run_git(&repo, &["add", "-A"])?;
        run_git(&repo, &["commit", "-m", "base"])?;
        let base_oid = run_git(&repo, &["rev-parse", "HEAD"])?;

        // 模拟远端提交 refs/remotes/origin/main
        run_git(&repo, &["checkout", "-b", "remote-tip"])?;
        std::fs::write(repo.join("remote.txt"), "r\n")?;
        run_git(&repo, &["add", "remote.txt"])?;
        run_git(&repo, &["commit", "-m", "remote"])?;
        let remote_oid = run_git(&repo, &["rev-parse", "HEAD"])?;
        run_git(
            &repo,
            &["update-ref", "refs/remotes/origin/main", &remote_oid],
        )?;

        // 本地分叉提交
        run_git(&repo, &["checkout", "main"])?;
        run_git(&repo, &["reset", "--hard", &base_oid])?;
        std::fs::write(repo.join("local.txt"), "l\n")?;
        run_git(&repo, &["add", "local.txt"])?;
        run_git(&repo, &["commit", "-m", "local"])?;
        run_git(&repo, &["branch", "--set-upstream-to=origin/main", "main"])?;

        use crate::LocalRegistry;
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey};
        use std::path::PathBuf;

        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let git_dir = common_id.path.clone();
        let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id,
            },
            relative_path: PathBuf::from("app"),
            git_dir,
        };
        let profile = Registration {
            workspace: WorkspaceRef {
                key: ws_key,
                root: ws_id,
                version: Uuid::new_v4(),
            },
            repositories: vec![co.clone()],
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let lw = LocalWorkspace::new(db, catalog);
        let before = std::sync::Arc::new(lw.history_tips(&co, &[], 50)?);

        let intent = Intent {
            action: Pull,
            parameter: "origin".into(),
            commit: None,
        };
        let plan_rebase = lw.prepare_action_tips_with_options(
            before.clone(),
            vec![],
            50,
            intent.clone(),
            FetchScope::CurrentBranch,
            PullStrategy::Rebase,
        )?;
        let plan_merge = lw.prepare_action_tips_with_options(
            before.clone(),
            vec![],
            50,
            intent,
            FetchScope::CurrentBranch,
            PullStrategy::Merge,
        )?;
        assert_ne!(plan_rebase.preview().digest, plan_merge.preview().digest);
        assert!(plan_rebase.detail().iter().any(|l| l.contains("变基")));
        assert!(plan_merge.detail().iter().any(|l| l.contains("合并")));

        // 真实执行变基，旧本地 OID 不再是新 HEAD 的祖先
        run_git(&repo, &["rebase", &remote_oid])?;
        let after = lw.history_tips(&co, &[], 50)?;
        assert!(verify_after(
            &repo,
            &before,
            &after,
            plan_rebase.preview(),
            PullStrategy::Rebase
        )?);
        assert!(!verify_after(
            &repo,
            &before,
            &after,
            plan_merge.preview(),
            PullStrategy::Merge
        )?);
        Ok(())
    }

    #[test]
    fn worktree_dirty_pull_provenance_conflict_guards_and_destructive_receipt() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<(bool, String)> {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()?;
            Ok((
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).trim().to_owned(),
            ))
        };
        let ws_root = temp.path().join("ws");
        let repo = ws_root.join("app");
        let wt = ws_root.join("app-wt");
        std::fs::create_dir_all(&repo)?;
        assert!(run_git(&repo, &["init", "-b", "main"])?.0);
        std::fs::write(repo.join("shared.txt"), "base\n")?;
        assert!(run_git(&repo, &["add", "."])?.0);
        assert!(run_git(&repo, &["commit", "-m", "base"])?.0);
        assert!(
            run_git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "wt-branch",
                    &wt.display().to_string(),
                    "main",
                ],
            )?
            .0
        );
        // 在 main 上制造远端与工作树分支冲突提交
        assert!(run_git(&repo, &["checkout", "-b", "conflict-src"])?.0);
        std::fs::write(repo.join("shared.txt"), "from-src\n")?;
        assert!(run_git(&repo, &["add", "shared.txt"])?.0);
        assert!(run_git(&repo, &["commit", "-m", "src"])?.0);
        let src_oid = Oid::parse(&run_git(&repo, &["rev-parse", "HEAD"])?.1)
            .ok_or_else(|| io::Error::other("bad src oid"))?;
        assert!(run_git(&repo, &["checkout", "main"])?.0);
        std::fs::write(repo.join("shared.txt"), "from-main\n")?;
        assert!(run_git(&repo, &["add", "shared.txt"])?.0);
        assert!(run_git(&repo, &["commit", "-m", "main change"])?.0);

        use crate::LocalRegistry;
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey};
        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let primary_co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id.clone(),
            },
            relative_path: PathBuf::from("app"),
            git_dir: common_id.path.clone(),
        };
        let profile = Registration {
            workspace: WorkspaceRef {
                key: ws_key,
                root: ws_id,
                version: Uuid::new_v4(),
            },
            repositories: vec![primary_co.clone()],
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let lw = LocalWorkspace::new(db.clone(), catalog.clone());

        // 1. 关联工作树上调用 discard_all_and_pull_with_options 不应报「非主检出位置」
        let wt_co = lw.resolve_worktree(&primary_co, &wt)?;
        let wt_err = lw
            .discard_all_and_pull_with_options(
                &wt_co,
                "missing-remote",
                &[],
                50,
                FetchScope::CurrentBranch,
                PullStrategy::Rebase,
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            !wt_err.contains("非主检出位置"),
            "linked worktree must not fail with primary_only: {wt_err}"
        );

        // 2. 破坏性批量丢弃生成审计 Receipt
        std::fs::write(repo.join("shared.txt"), "dirty-for-receipt\n")?;
        let _ = lw.quick_index_action(
            &primary_co,
            true,
            QuickIndexOp::DiscardTrackedPaths(vec![PathBuf::from("shared.txt")]),
        )?;
        let records = lw.action_records(&primary_co)?;
        assert!(
            records.iter().any(|r| r.title.contains("丢弃")),
            "expected discard receipt in action_records"
        );

        // 3. 外部未登记 MERGE_HEAD 应标记 operation_external=true 并被 control_git_operation 拒绝
        assert!(!run_git(&repo, &["merge", "--no-edit", src_oid.as_str()])?.0);
        let st_ext = lw.read_checkout_status(&primary_co)?;
        assert_eq!(st_ext.operation.as_deref(), Some("合并"));
        assert!(st_ext.operation_external);
        let ext_err = lw
            .control_git_operation(&primary_co, actions::OperationAction::Abort, None)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(ext_err.contains("外部"), "unexpected: {ext_err}");

        // 4. manual() 保护应拦截 save_conflict_file 与 resolve_conflict_side
        db.protect_acceptance(ws_key, false)?;
        let man_save = lw.save_conflict_file(&primary_co, Path::new("shared.txt"), "x\n", false);
        let man_side = lw.resolve_conflict_side(&primary_co, Path::new("shared.txt"), "ours");
        assert!(man_save.is_err() && man_side.is_err());
        db.protect_acceptance(ws_key, true)?;

        // 5. 策略禁止 Stage 时应拦截冲突写入
        let deny_raw = r#"{"schema_version":1,"workspace":{"git.actions":{"set":["fetch"]}}}"#;
        std::fs::write(db.policy_path(ws_key), deny_raw)?;
        let preview =
            gitspace_application::policy::preview_policy(&db, &lw, &catalog, Source::Draft)?;
        gitspace_application::policy::confirm_policy(&db, &lw, preview)?;
        assert!(
            lw.save_conflict_file(&primary_co, Path::new("shared.txt"), "x\n", false)
                .is_err()
        );
        assert!(
            lw.resolve_conflict_side(&primary_co, Path::new("shared.txt"), "ours")
                .is_err()
        );
        // 恢复默认策略
        let allow_raw = r#"{"schema_version":1}"#;
        std::fs::write(db.policy_path(ws_key), allow_raw)?;
        let preview2 =
            gitspace_application::policy::preview_policy(&db, &lw, &catalog, Source::Draft)?;
        gitspace_application::policy::confirm_policy(&db, &lw, preview2)?;

        // 同一仓内被外部替换的同类型操作不应继承旧登记。
        lw.record_op_provenance_entry(
            &primary_co,
            "merge",
            Some(gitspace_domain::history::GitOperationKind::Merge),
            None,
            Some("0000000000000000000000000000000000000000"),
            false,
        )?;
        assert!(lw.read_checkout_status(&primary_co)?.operation_external);
        assert!(
            lw.control_git_operation(&primary_co, actions::OperationAction::Abort, None)
                .is_err()
        );

        // 6. 模拟 GitSpace 登记归属后，Abort 可正常执行并清理归属记录
        lw.record_op_provenance(&primary_co, "合并")?;
        let st_owned = lw.read_checkout_status(&primary_co)?;
        assert!(!st_owned.operation_external);
        let abort_msg =
            lw.control_git_operation(&primary_co, actions::OperationAction::Abort, None)?;
        assert!(abort_msg.contains("已放弃") || abort_msg.contains("已中止"));
        assert!(lw.read_checkout_status(&primary_co)?.operation.is_none());

        // 7. index.lock 恒视为外部占用并被拒绝
        std::fs::write(primary_co.git_dir.join("index.lock"), b"lock")?;
        let st_lock = lw.read_checkout_status(&primary_co)?;
        assert!(st_lock.operation_external);
        assert!(
            lw.control_git_operation(&primary_co, actions::OperationAction::Abort, None)
                .is_err()
        );
        let _ = std::fs::remove_file(primary_co.git_dir.join("index.lock"));
        Ok(())
    }

    #[test]
    fn partial_stage_unstage_discard_and_stale_evidence_guard() -> io::Result<()> {
        use crate::LocalRegistry;
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        };
        let dir = tempfile::tempdir()?;
        let ws_root = dir.path().join("ws");
        let repo = ws_root.join("app");
        std::fs::create_dir_all(&repo)?;
        let _ = run_git(&repo, &["init", "-b", "main"])?;
        let _ = run_git(&repo, &["config", "user.name", "Tester"])?;
        let _ = run_git(&repo, &["config", "user.email", "tester@example.invalid"])?;
        let base = "head\nold1\n1\n2\n3\n4\n5\n6\nold2\n";
        std::fs::write(repo.join("doc.txt"), base)?;
        let _ = run_git(&repo, &["add", "doc.txt"])?;
        let _ = run_git(&repo, &["commit", "-m", "init"])?;

        let db = LocalRegistry::at(dir.path().join("data"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let git_dir = common_id.path.clone();
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let primary_co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id,
            },
            relative_path: PathBuf::from("app"),
            git_dir,
        };
        let profile = Registration {
            workspace: WorkspaceRef {
                key: ws_key,
                root: ws_id,
                version: Uuid::new_v4(),
            },
            repositories: vec![primary_co.clone()],
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let lw = LocalWorkspace::new(db, catalog);

        let working_edit = "head\nnew1\n1\n2\n3\n4\n5\n6\nnew2\n";
        std::fs::write(repo.join("doc.txt"), working_edit)?;
        let w_change = Change {
            side: Side::Working,
            code: 'M',
            path: PathBuf::from("doc.txt"),
            previous: None,
        };
        let sides_w = lw.checkout_sides(&primary_co, None, &w_change)?;
        let cmp_w = Comparison::text(&sides_w.left, &sides_w.right)
            .ok_or_else(|| io::Error::other("missing cmp_w"))?;
        let ev_w = sides_w.identity(Some(&cmp_w))?;

        // 1. 局部暂存 Hunk 1（保留 Hunk 2 未暂存）
        let _ = lw.quick_index_action(
            &primary_co,
            true,
            QuickIndexOp::StageSelection {
                change: w_change.clone(),
                selection: Selection::Hunk(1),
                evidence: ev_w.clone(),
            },
        )?;
        let staged_1 = run_git(&repo, &["show", ":doc.txt"])?;
        assert!(staged_1.contains("new1") && staged_1.contains("old2"));

        // 2. 过期 evidence 必须被拒绝
        let stale_res = lw.quick_index_action(
            &primary_co,
            true,
            QuickIndexOp::StageSelection {
                change: w_change.clone(),
                selection: Selection::Hunk(2),
                evidence: ev_w,
            },
        );
        assert!(stale_res.is_err());

        // 3. 局部丢弃剩余工作区 Hunk 2，并确认写入审计收据
        let sides_w2 = lw.checkout_sides(&primary_co, None, &w_change)?;
        let cmp_w2 = Comparison::text(&sides_w2.left, &sides_w2.right)
            .ok_or_else(|| io::Error::other("missing cmp_w2"))?;
        let ev_w2 = sides_w2.identity(Some(&cmp_w2))?;
        let _ = lw.quick_index_action(
            &primary_co,
            true,
            QuickIndexOp::DiscardSelection {
                change: w_change,
                selection: Selection::Hunk(1),
                evidence: ev_w2,
            },
        )?;
        assert_eq!(std::fs::read_to_string(repo.join("doc.txt"))?, staged_1);
        assert!(
            lw.action_records(&primary_co)?
                .iter()
                .any(|r| r.title.contains("丢弃"))
        );

        // 4. 再暂存 Hunk 2 后执行局部取消暂存 Lines
        let working_edit2 = "head\nnew1\n1\n2\n3\n4\n5\n6\nnew2\n";
        std::fs::write(repo.join("doc.txt"), working_edit2)?;
        let _ = run_git(&repo, &["add", "doc.txt"])?;
        let i_change = Change {
            side: Side::Index,
            code: 'M',
            path: PathBuf::from("doc.txt"),
            previous: None,
        };
        let head_oid = gitspace_git::head_status(&repo)?
            .1
            .and_then(|s| Oid::parse(&s));
        let sides_i = lw.checkout_sides(&primary_co, head_oid.as_ref(), &i_change)?;
        assert!(sides_i.ordinary);
        let cmp_i = Comparison::text(&sides_i.left, &sides_i.right)
            .ok_or_else(|| io::Error::other("missing cmp_i"))?;
        let ev_i = sides_i.identity(Some(&cmp_i))?;
        let _ = lw.quick_index_action(
            &primary_co,
            true,
            QuickIndexOp::UnstageSelection {
                change: i_change,
                selection: Selection::Hunk(1),
                evidence: ev_i,
            },
        )?;
        let staged_after_unstage = run_git(&repo, &["show", ":doc.txt"])?;
        assert!(
            staged_after_unstage.contains("old1") && staged_after_unstage.contains("new2"),
            "unexpected index after partial unstage: {staged_after_unstage}"
        );
        Ok(())
    }

    /// 验证主检出脏变更迁移至新工作树、含未跟踪文件自定义说明储藏以及三阶段冲突读取。
    #[test]
    fn migrate_dirty_to_worktree_stash_options_and_conflict_three_way() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let ws_root = temp.path().join("ws");
        let repo = ws_root.join("app");
        std::fs::create_dir_all(&repo)?;
        let _ = run_git(&repo, &["init", "-b", "main"])?;
        std::fs::write(repo.join("f.txt"), "base\n")?;
        let _ = run_git(&repo, &["add", "."])?;
        let _ = run_git(&repo, &["commit", "-m", "base"])?;

        use crate::LocalRegistry;
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey};
        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let primary_co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id.clone(),
            },
            relative_path: PathBuf::from("app"),
            git_dir: common_id.path,
        };
        let profile = Registration {
            workspace: WorkspaceRef {
                key: ws_key,
                root: ws_id,
                version: Uuid::new_v4(),
            },
            repositories: vec![primary_co.clone()],
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let lw = LocalWorkspace::new(db, catalog);

        // 1. 仅存在未跟踪文件时，StashOptions(include_untracked = true, message = "wip") 须放行并写入自定义说明。
        std::fs::write(repo.join("only-new.txt"), "draft\n")?;
        let h_new = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
        let plan_stash = lw.prepare_action_with(
            h_new,
            vec![],
            32,
            Intent {
                action: SaveStash,
                parameter: String::new(),
                commit: None,
            },
            ActionPlanOptions {
                fetch_scope: FetchScope::CurrentBranch,
                pull_strategy: PullStrategy::Rebase,
                push_options: PushOptions::default(),
                stash_options: StashOptions {
                    message: "wip-untracked".into(),
                    include_untracked: true,
                    keep_index: true,
                },
                rebase_messages: BTreeMap::new(),
            },
        )?;
        assert!(
            plan_stash.preview().reasons.is_empty(),
            "{:?}",
            plan_stash.preview().reasons
        );
        let _ = lw.execute_action(&plan_stash)?;
        assert!(!repo.join("only-new.txt").exists());
        assert!(run_git(&repo, &["stash", "list"])?.contains("wip-untracked"));

        // 2. 主检出脏变更（含已修改与未跟踪）一键迁移至新工作树，主检出恢复干净。
        std::fs::write(repo.join("f.txt"), "edited-in-primary\n")?;
        std::fs::write(repo.join("extra.txt"), "untracked-migrated\n")?;
        let migrated = lw.migrate_dirty_to_worktree(
            &primary_co,
            "feat/migrated",
            Path::new(".worktrees/migrated"),
        )?;
        assert!(migrated.popped_cleanly);
        assert_eq!(std::fs::read_to_string(repo.join("f.txt"))?, "base\n");
        assert!(!repo.join("extra.txt").exists());
        let wt_dir = ws_root.join(".worktrees/migrated");
        assert_eq!(
            std::fs::read_to_string(wt_dir.join("f.txt"))?,
            "edited-in-primary\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt_dir.join("extra.txt"))?,
            "untracked-migrated\n"
        );

        // 3. 在主检出制造文本冲突并验证 read_conflict_three_way 返回完整 base/ours/theirs/working。
        let _ = run_git(&repo, &["checkout", "-b", "theirs"])?;
        std::fs::write(repo.join("f.txt"), "theirs\n")?;
        let _ = run_git(&repo, &["add", "f.txt"])?;
        let _ = run_git(&repo, &["commit", "-m", "theirs"])?;
        let _ = run_git(&repo, &["checkout", "main"])?;
        std::fs::write(repo.join("f.txt"), "ours\n")?;
        let _ = run_git(&repo, &["add", "f.txt"])?;
        let _ = run_git(&repo, &["commit", "-m", "ours"])?;
        let _ = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["merge", "--no-edit", "theirs"])
            .output()?;
        let three_way = lw.read_conflict_three_way(&primary_co, Path::new("f.txt"))?;
        assert!(three_way.has_base && three_way.has_ours && three_way.has_theirs);
        assert!(!three_way.binary_or_oversize);
        assert_eq!(three_way.base.as_deref(), Some("base\n"));
        assert_eq!(three_way.ours.as_deref(), Some("ours\n"));
        assert_eq!(three_way.theirs.as_deref(), Some("theirs\n"));
        assert!(
            three_way
                .working
                .as_deref()
                .is_some_and(|w| w.contains("<<<<<<<"))
        );
        Ok(())
    }

    /// 验证 `execute_action_with_after` 支持复用自定义后态、`CommitIndex` 过滤视图兜底验单笔提交，
    /// 以及非索引操作跳过全量 `ls-files` 且正确落盘收据。
    #[test]
    fn execute_action_with_after_reuses_snapshot_and_verifies_filtered_commit() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let ws_root = temp.path().join("ws");
        let repo = ws_root.join("app");
        std::fs::create_dir_all(&repo)?;
        let _ = run_git(&repo, &["init", "-b", "main"])?;
        std::fs::write(repo.join("f.txt"), "base\n")?;
        let _ = run_git(&repo, &["add", "."])?;
        let _ = run_git(&repo, &["commit", "-m", "base"])?;

        use crate::LocalRegistry;
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey};
        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let ws_id = crate::identity(&ws_root)?;
        let common_id = crate::identity(&repo.join(".git"))?;
        let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let primary_co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id.clone(),
            },
            relative_path: PathBuf::from("app"),
            git_dir: common_id.path,
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        };
        let mut catalog = Catalog::default();
        catalog.active = Some(ws_key);
        catalog.workspaces.push(entry.clone());
        let profile = Registration {
            workspace: entry,
            repositories: vec![primary_co.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let lw = LocalWorkspace::new(db, catalog);

        let h0 = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
        let br_plan = lw.prepare_action(
            h0,
            None,
            32,
            Intent {
                action: NewBranch,
                parameter: "topic".into(),
                commit: lw.history(&primary_co, None, 32)?.oid,
            },
        )?;
        let mut callback_called = false;
        let (msg, after_h) = lw.execute_action_with_after(&br_plan, |reader, succeeded| {
            callback_called = succeeded;
            Some(reader.history_after_action(&primary_co, false))
        })?;
        assert!(callback_called);
        assert!(msg.contains("创建分支"));
        assert!(after_h.commits.is_empty());

        // 模拟过滤视图下提交后 `h.commits` 为空，`verify_after` 仍通过 `read_single_commit` 核实新提交。
        std::fs::write(repo.join("f.txt"), "changed\n")?;
        let _ = run_git(&repo, &["add", "f.txt"])?;
        let h1 = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
        let commit_plan = lw.prepare_action(
            h1,
            None,
            32,
            Intent {
                action: CommitIndex,
                parameter: "feat: filtered verify".into(),
                commit: None,
            },
        )?;
        let (cmsg, _) = lw.execute_action_with_after(&commit_plan, |reader, _| {
            Some(reader.history_after_action(&primary_co, false))
        })?;
        assert!(cmsg.contains("提交暂存区"));
        Ok(())
    }
}
