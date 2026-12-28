//! 单仓查询和操作预览。仓范围只取自本区登记；所有副作用都需要独立的受控执行入口。

use crate::{
    Catalog, Registry, WorkspaceReader, invalid,
    policy::{Fingerprint, PolicyStore, preview_git_policy},
};
use gitspace_domain::{CheckoutIdentity, history::*, policy::Operation};
use std::io;

/// UI 和其他受信命令调用者只提交类型化查询，不传入 shell 命令或任意目录。
pub trait HistoryReader: WorkspaceReader {
    /// 读取一个受管检出位置的本地状态和历史。
    fn history(
        &self,
        checkout: &CheckoutIdentity,
        start: Option<&Oid>,
        limit: usize,
    ) -> io::Result<History>;
    /// 查询多引用并集。单引用实现保持既有行为，不能悄悄丢掉其余分支。
    fn history_tips(
        &self,
        checkout: &CheckoutIdentity,
        tips: &[Oid],
        limit: usize,
    ) -> io::Result<History> {
        if tips.len() > 1 {
            return Err(invalid("此读取器不支持多引用历史"));
        }
        self.history(checkout, tips.first(), limit)
    }
    /// 核对检出状态、引用、储藏、引用日志与工作树相对 `shown` 无漂移（默认回退完整 `history_tips`）。
    fn verify_unchanged(&self, shown: &History, tips: &[Oid], limit: usize) -> io::Result<bool> {
        Ok(&self.history_tips(&shown.checkout, tips, limit)? == shown)
    }
    /// 文件列表由实际提交及所选父对象推导。
    fn changed(
        &self,
        checkout: &CheckoutIdentity,
        commit: &Commit,
        parent: usize,
    ) -> io::Result<Vec<Change>>;
    /// 只按固定版本和相对文件名生成补丁。
    fn diff(&self, checkout: &CheckoutIdentity, change: &Change) -> io::Result<Vec<u8>>;
    /// 核对分支可安全删除的必要条件。
    fn ancestor(&self, checkout: &CheckoutIdentity, base: &Oid, tip: &Oid) -> io::Result<bool>;
}

/// 影响说明的摘要不能当作一次性权限凭证。
#[derive(Clone, Debug)]
pub struct GitPreview {
    /// 已核对请求。
    pub intent: Intent,
    /// 仓库快照摘要。
    pub before: Fingerprint,
    /// 当前策略与来源摘要。
    pub config: Fingerprint,
    /// 申请绑定的参数摘要。
    pub digest: Fingerprint,
    /// 不可由批准绕开的阻因。
    pub reasons: Vec<String>,
    /// 操作权限的限制来源。
    pub trace: Vec<String>,
    /// 当次核对的目标对象。
    pub target: Option<Oid>,
}

/// 真实刷新后核对 UI 的原有选择。检查仓、引用、冲突和有效策略，不能据此直接执行。
pub fn preview_git(
    db: &impl PolicyStore,
    reader: &impl HistoryReader,
    catalog: &Catalog,
    shown: &History,
    start: Option<&Oid>,
    limit: usize,
    intent: Intent,
) -> io::Result<GitPreview> {
    preview_git_tips(
        db,
        reader,
        catalog,
        shown,
        start.map_or(&[], std::slice::from_ref),
        limit,
        intent,
    )
}

/// 预览与最终执行都必须按原查询范围重建快照，不能退回单条分支。
pub fn preview_git_tips(
    db: &impl PolicyStore,
    reader: &impl HistoryReader,
    catalog: &Catalog,
    shown: &History,
    tips: &[Oid],
    limit: usize,
    intent: Intent,
) -> io::Result<GitPreview> {
    use GitAction::*;
    let checkout = &shown.checkout;
    let (is_primary, name) = validate_git_scope(db, catalog, checkout)?;
    let policy = preview_git_policy(db, reader, catalog, &name)?;
    let row = policy
        .repositories()
        .first()
        .filter(|p| p.checkout.repo == checkout.repo && (!is_primary || p.checkout == *checkout))
        .ok_or_else(|| invalid("仓库登记已变化，请重新选择"))?;
    if (is_primary
        && (row.head != shown.head || row.oid.as_deref() != shown.oid.as_ref().map(Oid::as_str)))
        || !reader.verify_unchanged(shown, tips, limit)?
    {
        return Err(invalid("仓库状态或引用已变化，请先刷新再预览"));
    }
    let mut reasons = blockers(shown, &intent);
    let permissions = row
        .proposed
        .fields
        .get("git.actions")
        .ok_or_else(|| invalid("缺少 Git 权限上限"))?;
    let perms_conflicted = row
        .proposed
        .fields
        .get("permissions")
        .is_some_and(|f| f.conflict.is_some());
    // 仅校验与单仓 Git 直接相关的权限和动作白名单，避免无关 job.*/cicd.* 冲突连坐阻断 Git。
    if permissions.disabled
        || permissions.conflict.is_some()
        || perms_conflicted
        || !permissions.values.iter().any(|v| v == intent.action.key())
        || !row.proposed.allowed.contains(&Operation::SingleGit)
    {
        reasons.push("当前项目或仓库策略不允许该操作".into());
    }
    if matches!(intent.action, Rebase | AmendCommit | DropCommit)
        && !row.proposed.allowed.contains(&Operation::Reorder)
    {
        reasons.push("改写未推送本地历史超出当前执行权限".into());
    }
    finish_git_preview(
        reader,
        shown,
        intent,
        reasons,
        row.config.clone(),
        policy.digest().clone(),
        permissions.trace.clone(),
    )
}

/// 纯净 Git 模式预检：仅校验工作区归属、仓库已登记与 Git 实况无漂移，完全跳过策略文件与权限上限。
pub fn preview_git_tips_pure(
    db: &impl Registry,
    reader: &impl HistoryReader,
    catalog: &Catalog,
    shown: &History,
    tips: &[Oid],
    limit: usize,
    intent: Intent,
) -> io::Result<GitPreview> {
    let _ = validate_git_scope(db, catalog, &shown.checkout)?;
    if !reader.verify_unchanged(shown, tips, limit)? {
        return Err(invalid("仓库状态或引用已变化，请先刷新再预览"));
    }
    let cfg = Fingerprint::bytes(b"pure-git");
    let reasons = blockers(shown, &intent);
    finish_git_preview(
        reader,
        shown,
        intent,
        reasons,
        cfg.clone(),
        cfg,
        vec!["纯净 Git 模式 · 不受仓库策略与需求锁定影响，仅按 Git 实况核验".into()],
    )
}

/// 校验目标检出属于当前活动工作区且主仓已在登记清单中。
fn validate_git_scope(
    db: &impl Registry,
    catalog: &Catalog,
    checkout: &CheckoutIdentity,
) -> io::Result<(bool, String)> {
    if Some(checkout.repo.workspace) != catalog.active {
        return Err(invalid("当前区与仓库不符"));
    }
    let profile = db.read(catalog.find(checkout.repo.workspace)?)?;
    let primary = profile
        .repositories
        .iter()
        .find(|r| r.repo == checkout.repo)
        .ok_or_else(|| invalid("所选仓尚未在本区登记"))?;
    let is_primary = checkout.git_dir == checkout.repo.common.path;
    let name = primary
        .relative_path
        .to_str()
        .ok_or_else(|| invalid("仓名无法表示"))?;
    Ok((is_primary, name.to_owned()))
}

fn finish_git_preview(
    reader: &impl HistoryReader,
    fresh: &History,
    intent: Intent,
    mut reasons: Vec<String>,
    config: Fingerprint,
    policy_digest: Fingerprint,
    trace: Vec<String>,
) -> io::Result<GitPreview> {
    use GitAction::*;
    let checkout = &fresh.checkout;
    let find = |prefix: &str| {
        fresh
            .refs
            .iter()
            .find(|r| r.name == format!("{prefix}{}", intent.parameter))
            .map(|r| r.oid.clone())
    };
    let target = match intent.action {
        DeleteBranch | Switch => find("refs/heads/"),
        DeleteTag => find("refs/tags/"),
        ApplyStash | PopStash | DropStash => fresh
            .stashes
            .iter()
            .find(|s| s.selector == intent.parameter)
            .map(|s| s.oid.clone()),
        Pull => fresh.status.upstream.as_ref().and_then(|up| {
            fresh
                .refs
                .iter()
                .find(|r| r.name == format!("refs/remotes/{up}"))
                .map(|r| r.oid.clone())
        }),
        Push | SaveStash | Stage | Unstage | CommitIndex | AmendCommit | WorktreeAdd
        | WorktreeRemove | WorktreePrune => fresh.oid.clone(),
        Fetch => None,
        _ => intent.commit.clone(),
    };
    if intent.action == DeleteBranch
        && let Some(base) = &target
    {
        let tip = fresh
            .oid
            .as_ref()
            .ok_or_else(|| invalid("当前分支没有提交"))?;
        if !reader.ancestor(checkout, base, tip)? {
            reasons.push("目标分支尚未合入当前 HEAD".into())
        }
    }
    let before = Fingerprint::of(&fresh)?;
    let digest = Fingerprint::of(&(&before, &intent, &target, &policy_digest))?;
    Ok(GitPreview {
        intent,
        before,
        config,
        digest,
        reasons,
        trace,
        target,
    })
}
