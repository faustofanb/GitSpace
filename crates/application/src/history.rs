//! 单仓查询和操作预览。仓范围只取自本区登记；所有副作用都需要独立的受控执行入口。

use crate::{
    Catalog, WorkspaceReader, invalid,
    policy::{Fingerprint, PolicyStore, preview_scoped_policy},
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
    use GitAction::*;
    let checkout = &shown.checkout;
    if Some(checkout.repo.workspace) != catalog.active {
        return Err(invalid("当前区与仓库不符"));
    }
    let name = checkout
        .relative_path
        .to_str()
        .ok_or_else(|| invalid("仓名无法表示"))?;
    let policy = preview_scoped_policy(
        db,
        reader,
        catalog,
        &[(name.into(), Default::default())].into(),
    )?;
    let row = policy
        .repositories()
        .first()
        .filter(|p| p.checkout == *checkout)
        .ok_or_else(|| invalid("仓库登记已变化，请重新选择"))?;
    let fresh = reader.history(checkout, start, limit)?;
    if &fresh != shown
        || row.head != fresh.head
        || row.oid.as_deref() != fresh.oid.as_ref().map(Oid::as_str)
    {
        return Err(invalid("仓库状态或引用已变化，请先刷新再预览"));
    }
    let mut reasons = blockers(&fresh, &intent);
    let permissions = row
        .proposed
        .fields
        .get("git.actions")
        .ok_or_else(|| invalid("缺少 Git 权限上限"))?;
    if permissions.disabled
        || permissions.conflict.is_some()
        || !permissions.values.iter().any(|v| v == intent.action.key())
        || !row.proposed.allowed.contains(&Operation::SingleGit)
        || row.proposed.conflicted()
    {
        reasons.push("当前项目或仓库策略不允许该操作".into());
    }
    if intent.action == Rebase && !row.proposed.allowed.contains(&Operation::Reorder) {
        reasons.push("变基超出当前执行权限".into());
    }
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
        Push | SaveStash => fresh.oid.clone(),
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
    let digest = Fingerprint::of(&(&before, &intent, &target, policy.digest()))?;
    Ok(GitPreview {
        intent,
        before,
        config: row.config.clone(),
        digest,
        reasons,
        trace: permissions.trace.clone(),
        target,
    })
}
