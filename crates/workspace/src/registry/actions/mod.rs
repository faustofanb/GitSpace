//! 本人单仓动作。批准时重新取得与预览完全一致的快照，并持有登记和物理仓锁。
use super::{delivery::settings, read_json, read_regular, review::work_stamp, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    history::{GitPreview, HistoryReader, preview_git_tips, preview_git_tips_pure},
    policy::{Fingerprint, PolicyStore, Source},
    review::ReviewPort,
    trees::TreePort,
};
use gitspace_domain::{
    CheckoutIdentity, Head,
    history::{
        Change, FetchScope, GitAction::*, History, Intent, NO_TRACKED_STASH_REASON, Oid,
        PullStrategy, PushOptions, RemoteTransferOptions, Side, StashOptions,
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

mod conflicts;
mod plan;
mod provenance;
mod quick_index;
#[cfg(test)]
mod tests;
mod workflows;

pub(in crate::registry) use provenance::canonical_git_dir;
use provenance::{compatible_kind, operation_kind_to_git_action};

/// 局部暂存绑定展示时的两侧内容。审批不接受 UI 提供的替换字节。
#[derive(Clone)]
pub(super) struct IndexPlan {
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
    transfer: RemoteTransferOptions,
    stash_options: StashOptions,
    rebase_messages: BTreeMap<Oid, String>,
    pure_git: bool,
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
    /// 是否为纯净 Git 模式（跳过仓库策略、人工验收保护与需求锁定）。
    pub fn pure_git(&self) -> bool {
        self.pure_git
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
pub(super) struct Stamp {
    head: Option<Oid>,
    refs: Fingerprint,
    index: Fingerprint,
    work: Fingerprint,
    dirty: usize,
    conflict: bool,
}
impl Stamp {
    /// 按动作类别决定是否需要计算完整索引指纹：索引干净且非索引敏感动作时跳过大仓 `ls-files`。
    pub(super) fn capture_for_action(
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
    pub(super) fn capture_quick(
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
pub(super) struct Receipt {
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
    pub(super) fn display(&self) -> ActionRecord {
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
    /// 远端获取/拉取/推送附加开关。
    pub transfer: RemoteTransferOptions,
    /// 储藏选项。
    pub stash_options: StashOptions,
    /// 交互式变基逐笔说明覆盖。
    pub rebase_messages: BTreeMap<Oid, String>,
    /// 纯净 Git 模式：跳过仓库策略、人工验收保护与需求锁定，仅按 Git 实况核验。
    pub pure_git: bool,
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

    /// 限制单个检出的 `action-*.json` 历史收据数量（最多保留最近 128 份，按修改时间淘汰旧记录，永远保留 `keep_path`）。
    pub(super) fn prune_action_receipts(ws_dir: &Path, co_fp: &Fingerprint, keep_path: &Path) {
        const MAX_ACTION_RECEIPTS: usize = 128;
        let prefix = format!("action-{}-", co_fp.0);
        let Ok(entries) = std::fs::read_dir(ws_dir) else {
            return;
        };
        let mut rows = Vec::new();
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(name) = file.to_str() else {
                continue;
            };
            if !name.starts_with(&prefix) || !name.ends_with(".json") {
                continue;
            }
            let path = entry.path();
            if path == keep_path {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            rows.push((modified, path));
        }
        let budget = MAX_ACTION_RECEIPTS.saturating_sub(1);
        if rows.len() <= budget {
            return;
        }
        rows.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
        for (_, path) in rows.into_iter().skip(budget) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// 硬不变量守卫（纯净 Git 模式下亦强制生效）：阻止改写受管绑定中已纳入 `book.accepted` 或 `book.protected` 的文件。
    pub(super) fn ensure_review_book_unlocked(
        &self,
        journal: &gitspace_application::trees::Journal,
        co: &CheckoutIdentity,
        target_paths: Option<&[&Path]>,
        block_all: bool,
    ) -> io::Result<()> {
        let co_git_canon = canonical_git_dir(&co.git_dir);
        let Some(binding) = journal
            .bindings
            .iter()
            .find(|b| canonical_git_dir(&b.checkout.git_dir) == co_git_canon)
        else {
            return Ok(());
        };
        let Some(task) = &binding.owner else {
            return Ok(());
        };
        let book = <Self as ReviewPort>::book(self, task)?;
        let mut protected_paths: BTreeSet<&Path> = BTreeSet::new();
        for c in &book.accepted {
            protected_paths.insert(c.path.as_path());
            if let Some(prev) = &c.previous {
                protected_paths.insert(prev.as_path());
            }
        }
        for p in &book.protected {
            protected_paths.insert(p.as_path());
        }
        if protected_paths.is_empty() {
            return Ok(());
        }
        let blocked = block_all
            || target_paths.is_some_and(|ps| ps.iter().any(|p| protected_paths.contains(*p)));
        if blocked {
            return Err(io::Error::other(
                "目标文件已纳入需求审阅锁定或受保护暂存，请在需求审阅视图中核对变更",
            ));
        }
        Ok(())
    }

    /// 为工作流破坏性动作写入 `started` 审计收据。
    pub(super) fn begin_workflow_receipt(
        &self,
        co: &CheckoutIdentity,
        root: &Path,
        action_key: &str,
        status_before: &gitspace_domain::history::Status,
        plan_fp: Fingerprint,
    ) -> io::Result<(PathBuf, Receipt)> {
        let before_stamp = Stamp::capture_quick(root, &co.git_dir, status_before)?;
        let operation = Uuid::new_v4();
        let co_fp = Fingerprint::of(co)?;
        let file = self
            .registry
            .folder(co.repo.workspace)
            .join(format!("action-{}-{operation}.json", co_fp.0));
        let receipt = Receipt {
            checkout: co_fp,
            operation,
            action: action_key.into(),
            before: before_stamp,
            after: None,
            plan: plan_fp,
            target: None,
            started: SystemTime::now(),
            state: "started".into(),
        };
        write_json(&file, &receipt, false)?;
        Self::prune_action_receipts(
            &self.registry.folder(co.repo.workspace),
            &receipt.checkout,
            &file,
        );
        Ok((file, receipt))
    }

    /// 更新工作流审计收据终态（`verified` / `failed`）。
    pub(super) fn finish_workflow_receipt(
        file: &Path,
        receipt: &mut Receipt,
        root: &Path,
        co: &CheckoutIdentity,
        state: &str,
    ) {
        receipt.after = gitspace_git::history::read_status(root, &co.git_dir)
            .ok()
            .and_then(|st| Stamp::capture_quick(root, &co.git_dir, &st).ok());
        receipt.state = state.into();
        let _ = write_json(file, receipt, true);
    }
}
