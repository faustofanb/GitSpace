//! 本人单仓动作。批准时重新取得与预览完全一致的快照，并持有登记和物理仓锁。
use super::{delivery::settings, review::work_stamp, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    history::{GitPreview, HistoryReader, preview_git},
    policy::Fingerprint,
    trees::TreePort,
};
use gitspace_domain::{
    Head,
    history::{GitAction::*, History, Intent, Oid},
};
use gitspace_git::{actions, delivery, review};
use serde::Serialize;
use std::{
    io,
    path::Path,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

/// 用户可见的计划和不可变的请求持有相同的快照。敏感端点只在预览时展示。
#[derive(Clone)]
pub struct ActionPlan {
    preview: GitPreview,
    address: Option<String>,
    order: Vec<Oid>,
    detail: Vec<String>,
    start: Option<Oid>,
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
}

/// 引用、索引与工作文件分开审计。绝不保存仓文件正文或远端地址。
#[derive(Clone, Serialize)]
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
#[derive(Serialize)]
struct Receipt<'a> {
    operation: Uuid,
    action: &'static str,
    before: &'a Stamp,
    after: Option<Stamp>,
    plan: &'a Fingerprint,
    target: Option<&'a Oid>,
    started: SystemTime,
    state: &'static str,
}
impl LocalWorkspace {
    /// 仅独立主目录可走单仓动作。模板、任务分工和未完成操作保留各自入口。
    pub fn prepare_action(
        &self,
        shown: std::sync::Arc<History>,
        start: Option<Oid>,
        limit: usize,
        intent: Intent,
    ) -> io::Result<ActionPlan> {
        let co = &shown.checkout;
        if co.git_dir != co.repo.common.path {
            return Err(io::Error::other("受管任务树只读，请回原需求审阅或交付"));
        }
        let root = self.checkout_root(co)?;
        let mut preview = preview_git(
            &self.registry,
            self,
            &self.catalog,
            &shown,
            start.as_ref(),
            limit,
            intent,
        )?;
        let action = preview.intent.action;
        let journal = self.journal(co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            || journal.bindings.iter().any(|b| {
                b.checkout == *co
                    || matches!(&shown.head,Head::Branch(name) if name==&b.branch)
                    || matches!(action, Switch | DeleteBranch)
                        && preview.intent.parameter == b.branch
            })
        {
            preview
                .reasons
                .push("当前或目标分支由受管任务占用，需在原流程核对".into());
        }
        if self.registry.manual(co.repo.workspace)? {
            preview.reasons.push("本区人工验收保护中".into())
        }
        let hooks = delivery::hooks(&root)?;
        let config = settings(&co.git_dir, &[hooks.clone(), hooks.clone()])?;
        let stamp = Stamp::capture(&root, &shown)?;
        let mut detail = vec![format!(
            "HEAD {} · 索引 {} · 工作区 {}",
            stamp.head.as_ref().map_or("未提交", Oid::as_str),
            stamp.index.0,
            stamp.work.0
        )];
        let mut order = vec![];
        let mut address = None;
        if matches!(action, Merge | Pick | Rebase | Revert | Pull | Push) {
            detail.push(format!(
                "仅确认执行后才允许运行仓钩子 · {}",
                hooks.display()
            ));
        }
        if matches!(
            action,
            ResetHard | Switch | Merge | Rebase | Pull | Pick | Revert | ApplyStash | PopStash
        ) && delivery::has_ignored(&root)?
        {
            preview
                .reasons
                .push("主目录含忽略文件，未授权覆盖，请先保护本地材料".into());
        }
        if preview.reasons.is_empty() && matches!(action, Fetch | Pull | Push) {
            let url = actions::endpoint(&root, &preview.intent.parameter, action == Push)?;
            let branch = actions::remote_branch(&shown, &preview.intent)?;
            detail.push(format!("{url} · refs/heads/{branch}"));
            address = Some(url);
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
            match actions::permutation(&preview.intent.parameter, &ids) {
                Ok(new) => {
                    detail.push(format!(
                        "确认这些提交从未共享。新序 · {}",
                        new.iter().map(Oid::short).collect::<Vec<_>>().join(" → ")
                    ));
                    order = new
                }
                Err(_) => preview
                    .reasons
                    .push("输入全部原序编号，以空格分隔，不能省略或重复，且须改变顺序".into()),
            }
        }
        preview.digest = Fingerprint::of(&(
            &preview.digest,
            &stamp,
            &config,
            &address,
            &order,
            &journal,
            &detail,
        ))?;
        Ok(ActionPlan {
            preview,
            stamp,
            detail,
            order,
            address,
            start,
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
        let fresh = self.prepare_action(
            plan.shown.clone(),
            plan.start.clone(),
            plan.limit,
            old.intent.clone(),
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
        let file = self
            .registry
            .folder(co.repo.workspace)
            .join(format!("action-{}.json", plan.operation));
        let mut receipt = Receipt {
            operation: plan.operation,
            action: old.intent.action.key(),
            before: &plan.stamp,
            after: None,
            plan: &old.digest,
            target: old.target.as_ref(),
            started: SystemTime::now(),
            state: "started",
        };
        write_json(&file, &receipt, false)?;
        let outcome = actions::execute(
            &root,
            &plan.shown,
            &old.intent,
            fresh.address.as_deref(),
            &fresh.order,
        );
        let h = self.history(co, None, 64)?;
        let after = Stamp::capture(&root, &h)?;
        let verified = outcome.is_ok()
            && (old.intent.action != SaveStash || after.index == plan.stamp.index)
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
            "verified"
        } else {
            "check_actual_state"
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
        Pull => h.oid.as_ref() == target && h.head == before.head && clean,
        Merge => {
            h.head == before.head
                && clean
                && match (target, h.oid.as_ref()) {
                    (Some(base), Some(tip)) => gitspace_git::history::ancestor(root, base, tip)?,
                    _ => false,
                }
        }
        Pick | Revert | Rebase => h.head == before.head && h.oid != before.oid && clean,
        Fetch | Push => same,
        ApplyStash => same && h.stashes == before.stashes && !clean,
        PopStash | DropStash => same && stash(h) + 1 == stash(before),
        SaveStash => same && h.stashes.first() != before.stashes.first(),
    })
}
