//! 本人单仓动作。批准时重新取得与预览完全一致的快照，并持有登记和物理仓锁。
use super::{delivery::settings, review::work_stamp, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    history::{GitPreview, HistoryReader, preview_git_tips},
    policy::{Fingerprint, PolicyStore, Source},
    trees::TreePort,
};
use gitspace_domain::{
    Head,
    history::{Change, GitAction::*, History, Intent, Oid, Side},
    review::{Comparison, Selection, stage_allowed},
};
use gitspace_git::{actions, delivery, review};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::Path,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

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
    /// 不能只靠 status 文件名认定用户批准仍有效。
    fn capture(root: &Path, h: &History) -> io::Result<Self> {
        Ok(Self {
            head: h.oid.clone(),
            refs: Fingerprint::of(&(&h.head, &h.refs, &h.stashes, &h.reflog))?,
            index: Fingerprint::bytes(&review::entries(root, None)?),
            work: work_stamp(root, &h.status.changes)?,
            dirty: h.status.changes.len(),
            conflict: h.status.operation.is_some()
                || h.status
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
        self.checkout_root(co)?;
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
        self.build_plan(shown, tips, limit, intent, None)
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
        self.build_plan(shown, tips, limit, intent, Some((selection, displayed)))
    }

    /// 所有单仓变更共享同一权限、占用检查和失效策略。
    fn build_plan(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        request: Option<(Selection, Fingerprint)>,
    ) -> io::Result<ActionPlan> {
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
        let hooks = delivery::hooks(&root)?;
        let config = settings(&co.repo.common.path, &[hooks.clone(), hooks.clone()])?;
        let stamp = Stamp::capture(&root, &shown)?;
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
                        "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再优选"
                    ));
                } else {
                    detail.push("未发现与本地忽略文件的路径碰撞，无关忽略目录（如 target/node_modules）将原样保留".into());
                }
            }
        } else if action == ResetHard && delivery::has_ignored(&root)? {
            preview
                .reasons
                .push("主目录含忽略文件，未授权覆盖，请先保护本地材料".into());
        }
        if preview.reasons.is_empty() && matches!(action, Fetch | Pull | Push) {
            let url = actions::endpoint(&root, &preview.intent.parameter, action == Push)?;
            let branch = actions::remote_branch(&shown, &preview.intent)?;
            detail.push(format!("{url} · refs/heads/{branch}"));
            if let Some((ahead, behind)) = shown.status.ahead_behind {
                if action == Pull && ahead > 0 && behind > 0 {
                    detail.push(format!(
                        "本地领先 {ahead} 笔且落后 {behind} 笔（分支已分叉），拉取将自动执行合并提交；如遇冲突将中止并交由冲突解决器处理"
                    ));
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
                    "该提交已推送或被远端/标签引用，禁止直接删除；如需撤销请使用「还原提交」".into(),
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
        if preview.reasons.is_empty() && action == Rebase {
            let old = || io::Error::other("请选取当前分支 2–32 笔本地线性提交之前的基线");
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
                    let summary = plan
                        .iter()
                        .map(|(op, id)| {
                            let label = match op.as_str() {
                                "pick" => "保留",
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
        ))?;
        Ok(ActionPlan {
            index,
            preview,
            stamp,
            detail,
            worktree_dirty,
            order,
            address,
            tips,
            limit,
            shown,
            operation: Uuid::new_v4(),
            issued: Instant::now(),
        })
    }

    /// 从预览原样复建并持锁复核。命令即使失败也回读现场，不自动回滚用户操作。
    pub fn execute_action(&self, plan: &ActionPlan) -> io::Result<String> {
        let co = &plan.shown.checkout;
        let _lock = self.registry.lock_registry()?;
        let _repo = self.repo_lock(co)?;
        let old = &plan.preview;
        let fresh = self.build_plan(
            plan.shown.clone(),
            plan.tips.clone(),
            plan.limit,
            old.intent.clone(),
            plan.index.as_ref().map(|i| i.request.clone()),
        )?;
        if plan.issued.elapsed() >= Duration::from_secs(300)
            || !old.reasons.is_empty()
            || !fresh.preview.reasons.is_empty()
            || fresh.preview.digest != old.digest
        {
            return Err(io::Error::other(
                "批准过期、工作区变化或预检未通过，请重新核对",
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
                let mut now = (*plan.shown).clone();
                now.status = status;
                if inspected.head != plan.shown.head
                    || inspected.oid.as_deref() != plan.shown.oid.as_ref().map(Oid::as_str)
                    || now.status != plan.shown.status
                    || Fingerprint::of(&Stamp::capture(&root, &now)?)?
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
            let (effective_path, _) = crate::cicd::build_effective_toolchain_env_for_dir(
                &crate::cicd::CicdToolchainConfig::default(),
                &[],
                Some(&root),
            );
            actions::execute_with_options(
                &root,
                &plan.shown,
                &old.intent,
                fresh.address.as_deref(),
                &fresh.order,
                Some(effective_path.as_str()),
                !fresh.worktree_dirty.is_empty(),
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
            updated
        } else {
            self.history(co, None, 64)?
        };
        let after = Stamp::capture(&root, &h)?;
        let verified = outcome.is_ok()
            && (old.intent.action != SaveStash || after.index == plan.stamp.index)
            && (!matches!(old.intent.action, Stage | Unstage | StageAll | UnstageAll)
                || after.index != plan.stamp.index)
            && !after.conflict
            && verify_after(&root, &plan.shown, &h, old)?;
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
                "后态待核，禁止自动重试 · {result}"
            )));
        }
        Ok(result)
    }
}

/// 命令退出为零仍须核对目标引用、索引冲突与不应变化的当前分支。
fn verify_after(root: &Path, before: &History, h: &History, p: &GitPreview) -> io::Result<bool> {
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
            let first_line = name.trim().lines().next().unwrap_or("").trim();
            h.head == before.head
                && h.oid != before.oid
                && !h.status.changes.iter().any(|c| c.side == Side::Index)
                && h.commits
                    .iter()
                    .find(|c| Some(&c.oid) == h.oid.as_ref())
                    .is_some_and(|c| {
                        c.parents.as_slice() == before.oid.as_slice() && c.subject == first_line
                    })
        }
        AmendCommit => {
            let first_line = name.trim().lines().next().unwrap_or("").trim();
            let old_parents = before
                .commits
                .iter()
                .find(|c| Some(&c.oid) == before.oid.as_ref())
                .map(|c| c.parents.as_slice());
            h.head == before.head
                && !h.status.changes.iter().any(|c| c.side == Side::Index)
                && h.commits
                    .iter()
                    .find(|c| Some(&c.oid) == h.oid.as_ref())
                    .is_some_and(|c| {
                        old_parents.is_some_and(|p| c.parents.as_slice() == p)
                            && (name.trim().is_empty() || c.subject == first_line)
                    })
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
                let advanced_ok = match (before.oid.as_ref(), h.oid.as_ref()) {
                    (Some(old_oid), Some(new_oid)) => {
                        gitspace_git::history::ancestor(root, old_oid, new_oid)?
                    }
                    _ => true,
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
        Pick | Revert | Rebase => h.head == before.head && h.oid != before.oid && clean,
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
            same && !h
                .occupied
                .iter()
                .any(|o| o.path.to_string_lossy() == name.trim())
        }
        WorktreePrune => same && h.occupied.len() <= before.occupied.len(),
    })
}

impl LocalWorkspace {
    /// 读取指定检出目录的最新工作区状态（仅执行轻量 `status`，不重载提交历史）。
    pub fn read_checkout_status(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
    ) -> io::Result<gitspace_domain::history::Status> {
        let root = self.checkout_root(co)?;
        gitspace_git::history::read_status(&root, &co.git_dir)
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
            QuickIndexOp::StageFile(_) | QuickIndexOp::StagePaths(_) => Stage,
            QuickIndexOp::UnstageFile(_) | QuickIndexOp::UnstagePaths(_) => Unstage,
            QuickIndexOp::StageAll => StageAll,
            QuickIndexOp::UnstageAll => UnstageAll,
            QuickIndexOp::DiscardTrackedPaths(_) | QuickIndexOp::DeleteUntrackedPaths(_) => {
                DiscardFile
            }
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
        let _repo = self.repo_lock(co)?;
        let (status, message) = match &op {
            QuickIndexOp::StageFile(c) => (
                actions::quick_index(&root, &co.git_dir, has_head, Stage, Some(c))?,
                format!("已暂存 {}", c.path.display()),
            ),
            QuickIndexOp::UnstageFile(c) => (
                actions::quick_index(&root, &co.git_dir, has_head, Unstage, Some(c))?,
                format!("已取消暂存 {}", c.path.display()),
            ),
            QuickIndexOp::StageAll => (
                actions::quick_index(&root, &co.git_dir, has_head, StageAll, None)?,
                "已全部暂存".to_owned(),
            ),
            QuickIndexOp::UnstageAll => (
                actions::quick_index(&root, &co.git_dir, has_head, UnstageAll, None)?,
                "已全部取消暂存".to_owned(),
            ),
            QuickIndexOp::StagePaths(paths) => (
                actions::quick_index_paths(&root, &co.git_dir, has_head, Stage, paths)?,
                format!("已暂存 {} 个文件", paths.len()),
            ),
            QuickIndexOp::UnstagePaths(paths) => (
                actions::quick_index_paths(&root, &co.git_dir, has_head, Unstage, paths)?,
                format!("已取消暂存 {} 个文件", paths.len()),
            ),
            QuickIndexOp::DiscardTrackedPaths(paths) => (
                actions::quick_index_paths(&root, &co.git_dir, has_head, DiscardFile, paths)?,
                format!("已丢弃 {} 个文件的修改", paths.len()),
            ),
            QuickIndexOp::DeleteUntrackedPaths(paths) => (
                actions::delete_untracked_paths(&root, &co.git_dir, paths)?,
                format!("已删除 {} 个未跟踪文件", paths.len()),
            ),
            QuickIndexOp::IgnorePath(path) => (
                actions::append_gitignore(&root, &co.git_dir, path)?,
                format!("已添加到 .gitignore · {}", path.display()),
            ),
        };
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

    /// 写入手工编辑后的冲突文件，并可选校验无残留冲突标记后暂存标记为已解决。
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
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        let full = root.join(rel_path);
        let meta = std::fs::symlink_metadata(&full)?;
        if !meta.is_file() {
            return Err(io::Error::other("目标不是普通文件"));
        }
        std::fs::write(&full, content.as_bytes())?;
        if mark_resolved {
            actions::resolve_conflict(&root, rel_path, "mark")?;
        }
        Ok(())
    }

    /// 采用冲突文件的当前侧或对方侧并暂存标记已解决。
    pub fn resolve_conflict_side(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        side: &str,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        actions::resolve_conflict(&root, rel_path, side)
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
}
