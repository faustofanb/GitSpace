//! 人工单仓动作。只接受已验证的固定动作参数，无自由命令入口。
use super::{delivery::checked_command_with_path, query};
use gitspace_domain::{
    Head,
    history::{FetchScope, GitAction, History, Intent, Oid, blockers},
    policy::branch_name,
};
use std::{
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// 构造带明确上下文信息的 Git 动作错误（不回显仓配置、远端或凭据）。
fn action_err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// 校验单仓远端地址安全（支持 `https://`、`http://`、`ssh://` 与 SCP 风格 `user@host:path`，拒绝危险选项/外部协议）。
pub fn endpoint(root: &Path, remote: &str, push: bool) -> io::Result<String> {
    if !branch_name(remote)
        || remote.contains('/')
        || !super::inspect(root)?.remotes.iter().any(|r| r == remote)
    {
        return Err(io::Error::other("远端名未登记或有歧义"));
    }
    let result = query(root, &["remote", "get-url", "--all", remote])?;
    if !result.status.success() {
        return Err(io::Error::other("无法读取远端地址"));
    }
    let endpoint = super::output_line(&result.stdout)?.to_owned();
    if !is_safe_remote_url(&endpoint) {
        return Err(io::Error::other(
            "不支持或存在风险的远端地址格式（支持 https://、http://、ssh:// 与 git@host:path）",
        ));
    }
    let bad_flags = if push {
        r"^(remote\..*\.(uploadpack|receivepack|vcs|mirror)|push\.(pushoption|recursesubmodules))$"
    } else {
        r"^remote\..*\.(uploadpack|vcs|mirror)$"
    };
    let flags = query(
        root,
        &[
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            bad_flags,
        ],
    )?;
    if flags.status.code() != Some(1) {
        return Err(io::Error::other(
            "仓库存在受限远端传输配置（uploadpack/vcs/mirror/pushoption），已安全拦截",
        ));
    }
    if push {
        let value = query(root, &["remote", "get-url", "--push", "--all", remote])?;
        if !value.status.success() || super::output_line(&value.stdout)? != endpoint {
            return Err(io::Error::other(format!(
                "远端「{remote}」的推送地址与拉取地址不一致，已暂停推送以防误推"
            )));
        }
    }
    Ok(endpoint)
}

/// 校验远端地址属于安全网络协议且不含命令注入字符。
fn is_safe_remote_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.chars().any(char::is_control)
        || trimmed.contains(['?', '#', '\\'])
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.starts_with("file://") {
        return false;
    }
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("ssh://")
    {
        return true;
    }
    // 支持 SCP 风格 `user@host:org/repo.git`
    if let Some((left, right)) = trimmed.split_once(':')
        && !left.contains('/')
        && left.contains('@')
        && !right.is_empty()
        && !right.starts_with('/')
    {
        return true;
    }
    false
}
/// 限定当前分支与唯一跟踪引用，不隐式拉取同名以外的分支。
pub fn remote_branch(h: &History, i: &Intent) -> io::Result<String> {
    let Head::Branch(current) = &h.head else {
        return Err(io::Error::other(
            "当前处于游离 HEAD 状态，请先切换到本地分支后再操作",
        ));
    };
    let branch = if matches!(i.action, GitAction::Fetch | GitAction::Pull) {
        let upstream = h
            .status
            .upstream
            .as_deref()
            .and_then(|s| s.strip_prefix(&format!("{}/", i.parameter)));
        if i.action == GitAction::Pull {
            upstream.ok_or_else(|| {
                io::Error::other(format!(
                    "当前分支未关联远端「{}」的上游跟踪分支，无法拉取",
                    i.parameter
                ))
            })?
        } else {
            upstream.unwrap_or(current)
        }
    } else {
        current
    };
    if !branch_name(branch) {
        return Err(io::Error::other(format!("分支名称无效：{branch}")));
    }
    Ok(branch.into())
}
/// 构造单分支或全部分支远端获取的显式 refspec（强制刷新远端跟踪引用）。
fn fetch_refspec(remote: &str, branch: Option<&str>, scope: FetchScope) -> io::Result<String> {
    match scope {
        FetchScope::AllRemoteBranches => Ok(format!("+refs/heads/*:refs/remotes/{remote}/*")),
        FetchScope::CurrentBranch => {
            let b = branch.ok_or_else(|| action_err("缺少待获取的远端分支名"))?;
            Ok(format!("+refs/heads/{b}:refs/remotes/{remote}/{b}"))
        }
    }
}

/// 核对拉取获取远端引用前后，本地分支、提交、工作区变更、操作状态与上游绑定是否保持不变。
/// 刻意忽略 `ahead_behind`，因为 `fetch` 更新远端跟踪引用后该差距值必然变化。
fn pull_local_state_unchanged(
    before: &History,
    now: &super::GitSnapshot,
    now_status: &gitspace_domain::history::Status,
) -> bool {
    now.head == before.head
        && now.oid.as_deref() == before.oid.as_ref().map(Oid::as_str)
        && now_status.changes == before.status.changes
        && now_status.operation == before.status.operation
        && now_status.upstream == before.status.upstream
}

/// 远端传输（支持 HTTPS/HTTP/SSH 与用户全局凭据助手，禁止强推与子模块递归）。
fn transmit(
    root: &Path,
    h: &History,
    i: &Intent,
    address: &str,
    extra_path: Option<&str>,
    fetch_scope: FetchScope,
) -> io::Result<()> {
    let remote = i.parameter.as_str();
    let push = i.action == GitAction::Push;
    if endpoint(root, remote, push)? != address {
        return Err(io::Error::other(format!(
            "远端「{remote}」地址在预览后发生变化，请刷新后重新核对"
        )));
    }
    let net_args = ["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=30"];
    if !push {
        let branch = if i.action == GitAction::Fetch
            && fetch_scope == FetchScope::AllRemoteBranches
        {
            None
        } else {
            Some(remote_branch(h, i)?)
        };
        let refspec = fetch_refspec(remote, branch.as_deref(), fetch_scope)?;
        let mut fetch_cmd = checked_command_with_path(root, true, true, extra_path)?;
        fetch_cmd
            .env("GIT_ALLOW_PROTOCOL", "https:http:ssh")
            .args(net_args)
            .args([
                "fetch",
                "--no-tags",
                "--no-prune",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--refmap=",
                "--",
                remote,
                &refspec,
            ]);
        perform(&mut fetch_cmd)?;
        if i.action == GitAction::Fetch {
            return Ok(());
        }
        let branch = branch.ok_or_else(|| action_err("当前分支缺少上游跟踪引用，无法拉取"))?;
        let target = format!("refs/remotes/{remote}/{branch}");
        let fetched = query(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{target}^{{commit}}"),
            ],
        )?;
        if !fetched.status.success() {
            return Err(io::Error::other("未取得远端跟踪引用"));
        }
        let oid = Oid::parse(super::output_line(&fetched.stdout)?)
            .ok_or_else(|| io::Error::other("无法回读远端跟踪引用"))?;
        let now = super::inspect_checkout(root, h.checkout.git_dir == h.checkout.repo.common.path)?;
        let now_status = super::history::read_status(root, &h.checkout.git_dir)?;
        if !pull_local_state_unchanged(h, &now, &now_status) {
            return Err(io::Error::other(
                "拉取过程中本地分支或工作区状态发生变化，已中止合并并保留现场",
            ));
        }
        return merge_fetched_oid(root, oid.as_str(), extra_path);
    }
    let branch = remote_branch(h, i)?;
    let oid = h
        .oid
        .as_ref()
        .ok_or_else(|| io::Error::other("当前分支尚无提交记录，无法推送"))?
        .as_str();
    let target = format!("refs/heads/{branch}");
    let mut cmd = checked_command_with_path(root, true, true, extra_path)?;
    cmd.env("GIT_ALLOW_PROTOCOL", "https:http:ssh")
        .args(net_args)
        .args([
            "push",
            "--no-force",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "--",
            remote,
            &format!("{oid}:{target}"),
        ]);
    perform(&mut cmd)?;
    let mut check_cmd = checked_command_with_path(root, false, true, extra_path)?;
    let check = check_cmd
        .env("GIT_ALLOW_PROTOCOL", "https:http:ssh")
        .args(net_args)
        .args(["ls-remote", "--exit-code", "--heads", "--", remote, &target])
        .output()?;
    if !check.status.success() || super::output_line(&check.stdout)? != format!("{oid}\t{target}") {
        return Err(io::Error::other("远端结果待核，请勿直接重推"));
    }
    Ok(())
}

/// 将已获取的远端提交合入当前分支（可快进时自动快进，分叉时生成合并提交，冲突则中止保留现场）。
pub(crate) fn merge_fetched_oid(
    root: &Path,
    oid: &str,
    extra_path: Option<&str>,
) -> io::Result<()> {
    let mut merge_cmd = checked_command_with_path(root, true, true, extra_path)?;
    perform(merge_cmd.args(["merge", "--no-overwrite-ignore", "--no-edit", oid]))
}

/// 只接受完整排列，禁止通过指令、消息或省略变相执行脚本和删除提交。
pub fn permutation(input: &str, ids: &[Oid]) -> io::Result<Vec<Oid>> {
    if !(2..=32).contains(&ids.len()) {
        return Err(action_err("重排提交数量需在 2 至 32 笔之间"));
    }
    let mut order = vec![];
    for token in input.split_whitespace() {
        let id = token
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| ids.get(i))
            .ok_or_else(|| action_err(format!("变基重排序号无效：{token}")))?;
        if order.contains(id) {
            return Err(action_err(format!("变基重排包含重复序号：{token}")));
        }
        order.push(id.clone());
    }
    if order.len() != ids.len() || order == ids {
        return Err(action_err("变基重排必须覆盖全部提交且顺序须发生变化"));
    }
    Ok(order)
}
/// 仅接受完整排列或受限 `op:oid,...` 变基计划（禁止 `exec` 与遗漏/重复）。
pub fn parse_rebase_plan(input: &str, ids: &[Oid]) -> io::Result<Vec<(String, Oid)>> {
    let trimmed = input.trim();
    if trimmed.contains(':') {
        let mut plan = vec![];
        let mut seen = std::collections::BTreeSet::new();
        for token in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (op, raw_id) = token
                .split_once(':')
                .ok_or_else(|| action_err(format!("变基计划项格式无效（应为 op:oid）：{token}")))?;
            if !matches!(op, "pick" | "squash" | "fixup" | "drop") {
                return Err(action_err(format!(
                    "不支持的变基动作「{op}」（仅允许 pick/squash/fixup/drop）"
                )));
            }
            let oid = Oid::parse(raw_id)
                .ok_or_else(|| action_err(format!("变基计划提交号无效：{raw_id}")))?;
            if !ids.contains(&oid) {
                return Err(action_err(format!(
                    "变基计划包含范围外提交：{}",
                    oid.short()
                )));
            }
            if !seen.insert(oid.clone()) {
                return Err(action_err(format!(
                    "变基计划包含重复提交：{}",
                    oid.short()
                )));
            }
            plan.push((op.to_owned(), oid));
        }
        if plan.len() != ids.len() || !(1..=32).contains(&plan.len()) {
            return Err(action_err(
                "变基计划必须覆盖全部待处理提交（1 至 32 笔）",
            ));
        }
        let first_kept = plan.iter().find(|(op, _)| op != "drop");
        if first_kept.is_none()
            || matches!(
                first_kept.map(|(op, _)| op.as_str()),
                Some("squash" | "fixup")
            )
        {
            return Err(io::Error::other(
                "变基计划至少保留一笔且首笔不能是合并/压缩",
            ));
        }
        let unchanged = plan
            .iter()
            .zip(ids.iter())
            .all(|((op, id), orig)| op == "pick" && id == orig);
        if unchanged {
            return Err(io::Error::other("变基计划未发生任何顺序或动作变化"));
        }
        return Ok(plan);
    }
    let order = permutation(trimmed, ids)?;
    Ok(order
        .into_iter()
        .map(|id| ("pick".to_owned(), id))
        .collect())
}

/// 仅对 Git 生成的原 pick 行按批准计划改写（仅允许 pick/squash/fixup/drop）。
fn todo_plan(raw: &str, plan: &[(String, Oid)]) -> io::Result<String> {
    let mut seen = std::collections::BTreeSet::new();
    let expected: Vec<&Oid> = plan.iter().map(|(_, id)| id).collect();
    for line in raw.lines().filter(|s| !s.is_empty() && !s.starts_with('#')) {
        let mut parts = line.split_whitespace();
        let kind = parts.next();
        if kind != Some("pick") {
            return Err(action_err(format!(
                "变基清单包含非 pick 指令（{}），已安全拒绝",
                kind.unwrap_or("空")
            )));
        }
        let prefix = parts
            .next()
            .filter(|s| s.len() >= 7)
            .ok_or_else(|| action_err("变基清单中的提交号过短或缺失"))?;
        let mut matches = expected
            .iter()
            .copied()
            .filter(|id| id.as_str().starts_with(prefix));
        let id = matches
            .next()
            .ok_or_else(|| action_err(format!("变基清单中的提交 {prefix} 不在已批准计划内")))?;
        if matches.next().is_some() || !seen.insert(id) {
            return Err(action_err(format!(
                "变基清单中的提交 {prefix} 存在歧义或重复"
            )));
        }
    }
    if seen.len() != plan.len() || !(1..=32).contains(&seen.len()) {
        return Err(action_err("变基清单条目数量与已批准计划不一致"));
    }
    Ok(plan
        .iter()
        .map(|(op, id)| format!("{op} {}\n", id.as_str()))
        .collect())
}

/// 仅对 Git 生成的原 pick 行换序，不保留任何可执行扩展行。
#[cfg(test)]
fn todo(raw: &str, order: &[Oid]) -> io::Result<String> {
    let plan: Vec<(String, Oid)> = order
        .iter()
        .map(|id| ("pick".to_owned(), id.clone()))
        .collect();
    todo_plan(raw, &plan)
}
/// 解析主仓 `.git/` 目录或关联工作树 `.git` 文件中的真实 `gitdir`（拒绝符号链接 `.git`）。
pub fn resolve_git_dir(root: &Path) -> io::Result<PathBuf> {
    let dot = root.join(".git");
    let meta = dot.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        return Err(action_err("拒绝解析符号链接形式的 .git 路径"));
    }
    if meta.is_dir() {
        return dot.canonicalize();
    }
    if !meta.is_file() || meta.len() > 4096 {
        return Err(action_err(".git 控制文件格式异常或超过 4 KiB"));
    }
    let raw = std::fs::read_to_string(&dot)?;
    let first = raw.lines().next().unwrap_or("").trim_end_matches('\r');
    let target = first.strip_prefix("gitdir:").map(str::trim).unwrap_or("");
    if target.is_empty() || target.chars().any(char::is_control) {
        return Err(action_err(".git 文件缺少有效的 gitdir 指向"));
    }
    let candidate = Path::new(target);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let canonical = resolved.canonicalize()?;
    if !canonical.is_dir() {
        return Err(action_err("gitdir 指向的控制目录不存在或不是目录"));
    }
    Ok(canonical)
}

/// 仅 Git 调起。原地打开本次变基的独占清单，支持主仓与关联工作树，拒绝重定向和硬链接。
pub fn sequence_editor(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let root = std::env::current_dir()?;
    let git_dir = resolve_git_dir(&root)?;
    let allowed = git_dir.join("rebase-merge/git-rebase-todo");
    if path.canonicalize()? != allowed
        || !allowed.symlink_metadata()?.is_file()
        || !git_dir.join("rebase-merge/orig-head").is_file()
    {
        return Err(action_err(
            "交互式变基清单路径或现场校验未通过，已拒绝改写",
        ));
    }
    let plan = std::env::var("GITSPACE_SEQUENCE")
        .map_err(|_| action_err("缺少已批准的交互式变基计划环境变量"))?
        .split(',')
        .map(|s| {
            let (op, raw) = s.split_once(':').unwrap_or(("pick", s));
            if !matches!(op, "pick" | "squash" | "fixup" | "drop") {
                return Err(action_err(format!("不支持的变基动作：{op}")));
            }
            Ok((
                op.to_owned(),
                Oid::parse(raw).ok_or_else(|| action_err(format!("变基提交号无效：{raw}")))?,
            ))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&allowed)?;
    let meta = f.metadata()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() > 1024 * 1024
        || allowed.canonicalize()? != allowed
        || allowed.metadata()?.ino() != meta.ino()
    {
        return Err(action_err(
            "交互式变基清单文件存在硬链接、重定向或超出 1 MiB 上限",
        ));
    }
    let mut text = String::new();
    f.read_to_string(&mut text)?;
    let checked = todo_plan(&text, &plan)?;
    f.rewind()?;
    f.write_all(checked.as_bytes())?;
    f.set_len(checked.len() as u64)?;
    f.sync_all()
}
/// 仅根据成功退出与后续实况判定结果。失败时附带脱敏后的真实原因，不重置、不自动重放。
fn perform(cmd: &mut Command) -> io::Result<()> {
    let out = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()?;
    if !out.status.success() {
        return Err(io::Error::other(super::format_git_failure(
            "Git 执行",
            out.status,
            &out.stderr,
            &out.stdout,
        )));
    }
    Ok(())
}

/// 分派从预览得到的单一意图（兼容性包装，不注入额外工具链 `PATH`）。
pub fn execute(
    root: &Path,
    h: &History,
    i: &Intent,
    address: Option<&str>,
    order: &[Oid],
) -> io::Result<()> {
    execute_with_path(root, h, i, address, order, None)
}

/// 分派从预览得到的单一意图，并在用户确认的写操作/钩子/远端操作中注入安全工具链 `PATH`。
pub fn execute_with_path(
    root: &Path,
    h: &History,
    i: &Intent,
    address: Option<&str>,
    order: &[Oid],
    extra_path: Option<&str>,
) -> io::Result<()> {
    execute_with_options(root, h, i, address, order, extra_path, false)
}

/// 分派从预览得到的单一意图；`force_worktree` 仅在用户确认丢弃脏工作树变更后为 `true`。
pub fn execute_with_options(
    root: &Path,
    h: &History,
    i: &Intent,
    address: Option<&str>,
    order: &[Oid],
    extra_path: Option<&str>,
    force_worktree: bool,
) -> io::Result<()> {
    execute_with_fetch_scope(
        root,
        h,
        i,
        address,
        order,
        extra_path,
        force_worktree,
        FetchScope::CurrentBranch,
    )
}

/// 分派从预览得到的单一意图，并显式指定远端获取/拉取的分支同步范围。
#[allow(clippy::too_many_arguments)]
pub fn execute_with_fetch_scope(
    root: &Path,
    h: &History,
    i: &Intent,
    address: Option<&str>,
    order: &[Oid],
    extra_path: Option<&str>,
    force_worktree: bool,
    fetch_scope: FetchScope,
) -> io::Result<()> {
    use GitAction::*;
    let dot_git = root.join(".git");
    let valid_checkout =
        dot_git == h.checkout.git_dir || (dot_git.is_file() && h.checkout.git_dir.is_dir());
    let reasons = blockers(h, i);
    if !reasons.is_empty() {
        return Err(io::Error::other(format!(
            "操作前校验未通过：{}",
            reasons.join("；")
        )));
    }
    if !valid_checkout {
        return Err(io::Error::other(
            "检出目录与已登记的 Git 控制目录不符，请刷新后核对",
        ));
    }
    let name = i.parameter.as_str();
    let selected = || {
        i.commit
            .as_ref()
            .map(Oid::as_str)
            .ok_or_else(|| action_err("当前操作缺少目标提交号"))
    };
    let enable_hooks = matches!(i.action, Merge | Pick | Revert | Rebase | DropCommit);
    let allow_global = matches!(
        i.action,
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
    let mut cmd = checked_command_with_path(root, enable_hooks, allow_global, extra_path)?;
    let args = match i.action {
        // 暂存必须通过索引锁下的候选发布入口执行。
        Stage | Unstage => return Err(action_err("单文件暂存或取消暂存请通过索引锁入口执行")),
        StageAll => vec!["add", "-A"],
        UnstageAll => {
            if h.oid.is_some() {
                vec!["reset", "-q", "HEAD", "--"]
            } else {
                vec!["rm", "-r", "--cached", "--ignore-unmatch", "--", "."]
            }
        }
        DiscardFile => {
            let rel = Path::new(name);
            if !gitspace_domain::history::work_path(rel) {
                return Err(action_err(format!("文件路径越界或非法：{name}")));
            }
            let has_working = h
                .status
                .changes
                .iter()
                .any(|c| c.path == rel && c.side == gitspace_domain::history::Side::Working);
            if has_working {
                vec!["checkout", "--", name]
            } else {
                let is_new = h
                    .status
                    .changes
                    .iter()
                    .any(|c| c.path == rel && c.side == gitspace_domain::history::Side::New);
                if !is_new {
                    return Err(action_err(format!(
                        "目标文件当前没有可丢弃的工作区修改：{name}"
                    )));
                }
                let root_canon = root.canonicalize()?;
                let target = root.join(rel);
                if let Some(parent) = target.parent() {
                    let parent_canon = parent.canonicalize()?;
                    if !parent_canon.starts_with(&root_canon) {
                        return Err(action_err(format!("目标父目录超出仓库根目录：{name}")));
                    }
                }
                let meta = std::fs::symlink_metadata(&target)?;
                if meta.file_type().is_symlink() || meta.file_type().is_file() {
                    std::fs::remove_file(&target)?;
                } else if meta.file_type().is_dir() {
                    std::fs::remove_dir_all(&target)?;
                } else {
                    return Err(action_err(format!(
                        "目标不是普通文件、目录或符号链接：{name}"
                    )));
                }
                return Ok(());
            }
        }
        CommitIndex => return super::delivery::commit_index_with_path(root, name, extra_path),
        AmendCommit => return super::delivery::amend_commit_with_path(root, name, extra_path),
        Fetch | Push | Pull => {
            return transmit(
                root,
                h,
                i,
                address.ok_or_else(|| action_err("缺少已核对的远端传输地址"))?,
                extra_path,
                fetch_scope,
            );
        }
        NewBranch => vec!["branch", "--no-track", "--", name, selected()?],
        DeleteBranch => vec!["branch", "-d", "--", name],
        // 由 Git 在实际更新工作树时检查冲突，预览后新出现的本地材料同样受保护。
        Switch => vec!["switch", "--no-guess", "--no-overwrite-ignore", "--", name],
        CreateTag => vec!["tag", "--", name, selected()?],
        DeleteTag => vec!["tag", "-d", "--", name],
        Merge => vec!["merge", "--no-edit", "--no-overwrite-ignore", selected()?],
        ResetSoft => vec!["reset", "--soft", selected()?],
        ResetMixed => vec!["reset", "--mixed", selected()?],
        ResetHard => vec!["reset", "--hard", selected()?],
        Pick => vec!["cherry-pick", "--no-edit", selected()?],
        DropCommit => {
            let target_str = selected()?;
            let commit = h
                .commits
                .iter()
                .find(|c| c.oid.as_str() == target_str)
                .ok_or_else(|| action_err("当前历史快照中未找到待删除提交"))?;
            let [parent] = commit.parents.as_slice() else {
                return Err(action_err("仅支持删除单父普通提交（合并或根提交不支持）"));
            };
            vec![
                "rebase",
                "--no-autosquash",
                "--no-autostash",
                "--no-update-refs",
                "--no-rebase-merges",
                "--onto",
                parent.as_str(),
                target_str,
            ]
        }
        Revert => vec!["revert", "--no-edit", selected()?],
        SaveStash => vec!["stash", "push", "--keep-index"],
        ApplyStash => vec!["stash", "apply", name],
        PopStash => vec!["stash", "pop", name],
        DropStash => vec!["stash", "drop", name],
        WorktreeAdd => {
            let (rel, branch) = name
                .split_once('|')
                .ok_or_else(|| action_err("新建工作树参数格式无效（应为 路径|分支）"))?;
            let target = root.join(rel.trim());
            let mut wt_cmd = checked_command_with_path(root, false, false, extra_path)?;
            return perform(wt_cmd.args([
                "worktree",
                "add",
                "-b",
                branch.trim(),
                "--",
                target
                    .to_str()
                    .ok_or_else(|| action_err("工作树目标路径不是有效的 UTF-8"))?,
            ]));
        }
        WorktreeRemove => {
            let mut wt_cmd = checked_command_with_path(root, false, false, extra_path)?;
            if force_worktree {
                return perform(wt_cmd.args(["worktree", "remove", "--force", "--", name.trim()]));
            }
            return perform(wt_cmd.args(["worktree", "remove", "--", name.trim()]));
        }
        WorktreePrune => vec!["worktree", "prune"],
        Rebase => {
            let sequence = if i.parameter.trim().contains(':') {
                i.parameter.trim().to_owned()
            } else {
                if !(2..=32).contains(&order.len()) {
                    return Err(action_err("交互式变基重排数量需在 2 至 32 笔之间"));
                }
                order.iter().map(Oid::as_str).collect::<Vec<_>>().join(",")
            };
            cmd.env(
                "GIT_SEQUENCE_EDITOR",
                r#""$GITSPACE_EXECUTABLE" --gitspace-sequence"#,
            )
            .env("GITSPACE_EXECUTABLE", std::env::current_exe()?)
            .env("GITSPACE_SEQUENCE", sequence);
            vec![
                "-c",
                "rebase.abbreviateCommands=false",
                "-c",
                "core.commentChar=#",
                "rebase",
                "--interactive",
                "--no-autosquash",
                "--no-autostash",
                "--no-update-refs",
                "--no-rebase-merges",
                "--reapply-cherry-picks",
                selected()?,
            ]
        }
    };
    perform(cmd.args(args))
}

/// 单文件受控冲突处置：`ours` / `theirs` 检出对应侧并暂存，`mark` 仅在无冲突标记后暂存。
pub fn resolve_conflict(root: &Path, path: &Path, mode: &str) -> io::Result<()> {
    let rel = path
        .to_str()
        .ok_or_else(|| action_err("冲突文件路径不是有效的 UTF-8"))?;
    match mode {
        "ours" | "theirs" => {
            let flag = if mode == "ours" { "--ours" } else { "--theirs" };
            perform(
                checked_command_with_path(root, false, false, None)?
                    .args(["checkout", flag, "--", rel]),
            )?;
            perform(checked_command_with_path(root, false, false, None)?.args(["add", "--", rel]))
        }
        "mark" => {
            let full = root.join(path);
            let bytes = std::fs::read(&full)?;
            if bytes.len() > 2 * 1024 * 1024 {
                return Err(io::Error::other("文件超过 2 MiB，请人工确认"));
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| io::Error::other("非 UTF-8 文件，无法自动检查冲突标记"))?;
            if text.lines().any(|l| {
                l.starts_with("<<<<<<<") || l.starts_with("=======") || l.starts_with(">>>>>>>")
            }) {
                return Err(io::Error::other(
                    "文件仍包含未清理的冲突标记，禁止标记已解决",
                ));
            }
            perform(checked_command_with_path(root, false, false, None)?.args(["add", "--", rel]))
        }
        _ => Err(action_err(format!("不支持的冲突解决方式：{mode}"))),
    }
}

/// 快速执行整文件或全量暂存/取消暂存，并直接返回最新工作区状态（跳过冗余 `git config` 与历史读取）。
pub fn quick_index(
    root: &Path,
    git_dir: &Path,
    has_head: bool,
    action: GitAction,
    change: Option<&gitspace_domain::history::Change>,
) -> io::Result<gitspace_domain::history::Status> {
    use GitAction::*;
    if let Some(op) = super::history::active_operation(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {op} 中，请先处理当前操作"
        )));
    }
    let mut cmd = checked_command_with_path(root, false, false, None)?;
    match action {
        Stage => {
            let c = change.ok_or_else(|| action_err("暂存操作缺少目标变更项"))?;
            if !gitspace_domain::history::work_path(&c.path)
                || c.previous
                    .as_ref()
                    .is_some_and(|p| !gitspace_domain::history::work_path(p))
            {
                return Err(action_err("暂存文件路径越界或非法"));
            }
            cmd.args(["add", "--all", "--"])
                .args(c.previous.iter())
                .arg(&c.path);
        }
        Unstage => {
            let c = change.ok_or_else(|| action_err("取消暂存操作缺少目标变更项"))?;
            if !gitspace_domain::history::work_path(&c.path)
                || c.previous
                    .as_ref()
                    .is_some_and(|p| !gitspace_domain::history::work_path(p))
            {
                return Err(action_err("取消暂存文件路径越界或非法"));
            }
            if has_head {
                cmd.args(["reset", "-q", "HEAD", "--"]);
            } else {
                cmd.args(["update-index", "--force-remove", "--"]);
            }
            cmd.args(c.previous.iter()).arg(&c.path);
        }
        StageAll => {
            cmd.args(["add", "-A"]);
        }
        UnstageAll => {
            if has_head {
                cmd.args(["reset", "-q", "HEAD", "--"]);
            } else {
                cmd.args(["rm", "-r", "--cached", "--ignore-unmatch", "--", "."]);
            }
        }
        _ => return Err(action_err("当前操作不支持快速索引通道")),
    }
    perform(&mut cmd)?;
    super::history::read_status_after_filter_check(root, git_dir, None)
}

/// 对指定相对路径集合批量执行暂存、取消暂存或丢弃已跟踪工作区修改，并返回最新工作区状态。
pub fn quick_index_paths(
    root: &Path,
    git_dir: &Path,
    has_head: bool,
    action: GitAction,
    paths: &[PathBuf],
) -> io::Result<gitspace_domain::history::Status> {
    use GitAction::*;
    if let Some(op) = super::history::active_operation(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {op} 中，请先处理当前操作"
        )));
    }
    if paths.is_empty() {
        return super::history::read_status_after_filter_check(root, git_dir, None);
    }
    for p in paths {
        if !gitspace_domain::history::work_path(p) {
            return Err(action_err(format!("文件路径越界或非法：{}", p.display())));
        }
    }
    let mut cmd = checked_command_with_path(root, false, false, None)?;
    match action {
        Stage => {
            cmd.args(["add", "--all", "--"]).args(paths);
        }
        Unstage => {
            if has_head {
                cmd.args(["reset", "-q", "HEAD", "--"]).args(paths);
            } else {
                cmd.args(["update-index", "--force-remove", "--"])
                    .args(paths);
            }
        }
        DiscardFile => {
            cmd.args(["checkout", "--"]).args(paths);
        }
        _ => return Err(action_err("当前操作不支持批量索引通道")),
    }
    perform(&mut cmd)?;
    super::history::read_status_after_filter_check(root, git_dir, None)
}

/// 批量删除确认过的未跟踪普通文件/符号链接（严格拒绝已跟踪路径、目录与越界路径）。
pub fn delete_untracked_paths(
    root: &Path,
    git_dir: &Path,
    paths: &[PathBuf],
) -> io::Result<gitspace_domain::history::Status> {
    if let Some(op) = super::history::active_operation(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {op} 中，请先处理当前操作"
        )));
    }
    if paths.is_empty() {
        return super::history::read_status_after_filter_check(root, git_dir, None);
    }
    let root_canon = root.canonicalize()?;
    let current = super::history::read_status(root, git_dir)?;
    let untracked: std::collections::BTreeSet<&Path> = current
        .changes
        .iter()
        .filter(|c| c.side == gitspace_domain::history::Side::New)
        .map(|c| c.path.as_path())
        .collect();
    for rel in paths {
        if !gitspace_domain::history::work_path(rel) {
            return Err(io::Error::other(format!(
                "路径越界或非法，拒绝删除：{}",
                rel.display()
            )));
        }
        if !untracked.contains(rel.as_path()) {
            return Err(io::Error::other(format!(
                "目标并非未跟踪文件，拒绝删除：{}",
                rel.display()
            )));
        }
        let target = root.join(rel);
        if let Some(parent) = target.parent() {
            let parent_canon = parent.canonicalize()?;
            if !parent_canon.starts_with(&root_canon) {
                return Err(io::Error::other(format!(
                    "父目录超出仓库根目录，拒绝删除：{}",
                    rel.display()
                )));
            }
        }
        let meta = std::fs::symlink_metadata(&target)?;
        if !(meta.file_type().is_file() || meta.file_type().is_symlink()) {
            return Err(io::Error::other(format!(
                "目标不是普通文件或符号链接，拒绝删除：{}",
                rel.display()
            )));
        }
    }
    for rel in paths {
        let target = root.join(rel);
        std::fs::remove_file(&target)?;
    }
    super::history::read_status_after_filter_check(root, git_dir, None)
}

/// 将相对路径安全追加至仓库根 `.gitignore`（规范化路径、防越界、防重复写入），并返回最新工作区状态。
pub fn append_gitignore(
    root: &Path,
    git_dir: &Path,
    rel_path: &Path,
) -> io::Result<gitspace_domain::history::Status> {
    use std::path::Component;
    if let Some(op) = super::history::active_operation(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {op} 中，请先处理当前操作"
        )));
    }
    if !gitspace_domain::history::work_path(rel_path) || rel_path == Path::new(".gitignore") {
        return Err(action_err(format!(
            "不能将该路径加入 .gitignore：{}",
            rel_path.display()
        )));
    }
    let mut parts = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(s) => {
                let seg = s
                    .to_str()
                    .ok_or_else(|| action_err("待忽略路径包含非 UTF-8 字符"))?;
                if seg.contains('\n') || seg.contains('\r') {
                    return Err(action_err("待忽略路径包含换行符，已安全拒绝"));
                }
                parts.push(seg);
            }
            _ => return Err(action_err("待忽略路径仅支持相对普通路径")),
        }
    }
    if parts.is_empty() {
        return Err(action_err("待忽略路径为空"));
    }
    let pattern = parts.join("/");
    let root_canon = root.canonicalize()?;
    let ignore_path = root.join(".gitignore");
    let mut content = match std::fs::symlink_metadata(&ignore_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target_canon = ignore_path.canonicalize()?;
                if !target_canon.starts_with(&root_canon) || !target_canon.is_file() {
                    return Err(action_err(".gitignore 符号链接超出仓库范围或不是普通文件"));
                }
                std::fs::read_to_string(&target_canon)?
            } else if meta.file_type().is_file() {
                std::fs::read_to_string(&ignore_path)?
            } else {
                return Err(action_err(".gitignore 不是普通文件"));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let rooted = format!("/{pattern}");
    let exists = content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == pattern || trimmed == rooted
    });
    if !exists {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&pattern);
        content.push('\n');
        std::fs::write(&ignore_path, content)?;
    }
    super::history::read_status_after_filter_check(root, git_dir, None)
}

/// 安全丢弃工作区与索引中的全部未提交变更（已暂存、未暂存与未跟踪文件），
/// 严格保留 `.gitignore` 忽略目录与文件（绝不使用 `git clean -x`）。
pub fn discard_all_uncommitted(
    root: &Path,
    git_dir: &Path,
    has_head: bool,
) -> io::Result<gitspace_domain::history::Status> {
    if let Some(op) = super::history::active_operation(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {op} 中，拒绝自动丢弃变更，请先处理当前操作"
        )));
    }
    let current = super::history::read_status(root, git_dir)?;
    if current
        .changes
        .iter()
        .any(|c| c.side == gitspace_domain::history::Side::Conflict)
    {
        return Err(io::Error::other(
            "仓库存在未解决的代码冲突，拒绝自动丢弃变更，请前往「工作区变更」逐个解决",
        ));
    }
    let mut reset_cmd = checked_command_with_path(root, false, false, None)?;
    if has_head {
        reset_cmd.args(["reset", "--hard", "HEAD"]);
    } else {
        reset_cmd.args(["rm", "-r", "--cached", "--ignore-unmatch", "--", "."]);
    }
    perform(&mut reset_cmd)?;

    let after_reset = super::history::read_status(root, git_dir)?;
    let untracked: Vec<PathBuf> = after_reset
        .changes
        .iter()
        .filter(|c| c.side == gitspace_domain::history::Side::New)
        .map(|c| c.path.clone())
        .collect();
    if !untracked.is_empty() {
        let root_canon = root.canonicalize()?;
        let _ = delete_untracked_paths(root, git_dir, &untracked)?;
        for rel in &untracked {
            let mut dir_opt = root.join(rel).parent().map(Path::to_path_buf);
            while let Some(dir) = dir_opt {
                let Ok(dir_canon) = dir.canonicalize() else {
                    break;
                };
                if dir_canon == root_canon || !dir_canon.starts_with(&root_canon) {
                    break;
                }
                if std::fs::remove_dir(&dir_canon).is_err() {
                    break;
                }
                dir_opt = dir.parent().map(Path::to_path_buf);
            }
        }
    }
    super::history::read_status(root, git_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 拒绝重复、遗漏、命令注入和不完整的交互式清单。
    #[test]
    fn sequence_is_only_a_permutation() -> io::Result<()> {
        let ids = ["a", "b"]
            .map(|c| Oid::parse(&c.repeat(40)).ok_or_else(|| action_err("测试提交号无效")))
            .into_iter()
            .collect::<io::Result<Vec<_>>>()?;
        for invalid in ["1 1", "1", "2 exec 1", "1 2", "0 2", "3 1"] {
            assert!(permutation(invalid, &ids).is_err())
        }
        let order = permutation("2 1", &ids)?;
        let line = todo("pick aaaaaaa a\npick bbbbbbb b\n# comment\n", &order)?;
        assert!(line.starts_with("pick bbbbb"));
        assert!(todo("pick aaaaaaa a\nexec invalid\n", &order).is_err());
        Ok(())
    }

    /// 验证 `resolve_git_dir` 支持主仓目录与关联工作树指针文件，并拒绝符号链接 `.git`。
    #[test]
    fn resolve_git_dir_handles_primary_linked_and_rejects_symlink() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-gitdir-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            // 1. 主仓 `.git/` 目录
            let primary = base.join("primary");
            std::fs::create_dir_all(primary.join(".git"))?;
            assert_eq!(
                resolve_git_dir(&primary)?,
                primary.join(".git").canonicalize()?
            );

            // 2. 关联工作树 `.git` 文件（相对路径与绝对路径）
            let common_wt = primary.join(".git/worktrees/wt1");
            std::fs::create_dir_all(&common_wt)?;
            let linked_abs = base.join("linked-abs");
            std::fs::create_dir_all(&linked_abs)?;
            std::fs::write(
                linked_abs.join(".git"),
                format!("gitdir: {}\n", common_wt.display()),
            )?;
            assert_eq!(resolve_git_dir(&linked_abs)?, common_wt.canonicalize()?);

            let linked_rel = base.join("linked-rel");
            std::fs::create_dir_all(&linked_rel)?;
            std::fs::write(
                linked_rel.join(".git"),
                "gitdir: ../primary/.git/worktrees/wt1\n",
            )?;
            assert_eq!(resolve_git_dir(&linked_rel)?, common_wt.canonicalize()?);

            // 3. 符号链接 `.git` 必须被拒绝
            #[cfg(unix)]
            {
                let linked_sym = base.join("linked-sym");
                std::fs::create_dir_all(&linked_sym)?;
                std::os::unix::fs::symlink(primary.join(".git"), linked_sym.join(".git"))?;
                assert!(resolve_git_dir(&linked_sym).is_err());
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn remote_url_allowlist_accepts_https_ssh_scp_and_rejects_unsafe() {
        assert!(is_safe_remote_url("https://github.com/org/repo.git"));
        assert!(is_safe_remote_url("http://git.local/org/repo.git"));
        assert!(is_safe_remote_url("ssh://git@github.com/org/repo.git"));
        assert!(is_safe_remote_url("git@github.com:org/repo.git"));
        assert!(!is_safe_remote_url("ext::sh -c evil"));
        assert!(!is_safe_remote_url("file:///tmp/repo"));
        assert!(!is_safe_remote_url("--upload-pack=sh"));
        assert!(!is_safe_remote_url("https://example.com/repo.git?x=1"));
        assert!(!is_safe_remote_url("https://example.com/a b.git"));
    }

    #[test]
    fn commit_collides_with_ignored_ignores_unrelated_dirs_and_catches_real_collision()
    -> io::Result<()> {
        let base = std::env::temp_dir().join(format!(
            "gitspace-ignored-collide-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let res = (|| -> io::Result<()> {
            std::fs::create_dir_all(&base)?;
            let run_git = |args: &[&str]| -> io::Result<std::process::Output> {
                let out = std::process::Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(out)
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::write(base.join(".gitignore"), "target/\nlocal.env\n")?;
            std::fs::write(base.join("a.txt"), "1\n")?;
            run_git(&["add", ".gitignore", "a.txt"])?;
            run_git(&["commit", "-m", "init"])?;
            std::fs::create_dir_all(base.join("target"))?;
            std::fs::write(base.join("target/cache.bin"), "cache")?;
            std::fs::write(base.join("a.txt"), "2\n")?;
            run_git(&["add", "a.txt"])?;
            run_git(&["commit", "-m", "feat: multi\nline without blank"])?;
            let oid_out = run_git(&["rev-parse", "HEAD"])?;
            let oid = Oid::parse(String::from_utf8_lossy(&oid_out.stdout).trim())
                .ok_or_else(|| io::Error::other("bad oid"))?;
            // 无关的 target/cache.bin 不得被误报为碰撞
            assert!(super::super::delivery::commit_collides_with_ignored(&base, &oid)?.is_empty());
            // 校验无空行多行提交经 history::read 只展示第一行
            let canon = base.canonicalize()?;
            let co = gitspace_domain::CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: gitspace_domain::WorkspaceKey::fresh(),
                    common: gitspace_domain::DirectoryIdentity {
                        path: canon.join(".git"),
                        inode: 0,
                        created: None,
                    },
                },
                git_dir: canon.join(".git"),
                relative_path: PathBuf::from("."),
            };
            let h = super::super::history::read(&canon, &co, None, 10)?;
            assert_eq!(h.commits[0].subject, "feat: multi");
            // 真实同名忽略文件碰撞必须检出
            std::fs::write(base.join("local.env"), "tracked\n")?;
            run_git(&["add", "-f", "local.env"])?;
            run_git(&["commit", "-m", "track env"])?;
            let c2 = Oid::parse(
                String::from_utf8_lossy(&run_git(&["rev-parse", "HEAD"])?.stdout).trim(),
            )
            .ok_or_else(|| io::Error::other("bad oid"))?;
            run_git(&["reset", "--hard", oid.as_str()])?;
            std::fs::write(base.join("local.env"), "secret-local\n")?;
            let hits = super::super::delivery::commit_collides_with_ignored(&base, &c2)?;
            assert_eq!(hits, vec![PathBuf::from("local.env")]);
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn batch_index_and_delete_untracked_verify_paths_and_refuse_tracked() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-batch-index-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<()> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(())
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::create_dir_all(base.join("dir"))?;
            std::fs::write(base.join("dir/a.txt"), "v1\n")?;
            std::fs::write(base.join("dir/b.txt"), "v1\n")?;
            run_git(&["add", "-A"])?;
            run_git(&["commit", "-m", "init"])?;

            let git_dir = base.join(".git");
            // 修改两个已跟踪文件并新增两个未跟踪文件
            std::fs::write(base.join("dir/a.txt"), "v2\n")?;
            std::fs::write(base.join("dir/b.txt"), "v2\n")?;
            std::fs::write(base.join("dir/u1.txt"), "new1\n")?;
            std::fs::write(base.join("dir/u2.txt"), "new2\n")?;

            let tracked = vec![PathBuf::from("dir/a.txt"), PathBuf::from("dir/b.txt")];
            let untracked = vec![PathBuf::from("dir/u1.txt"), PathBuf::from("dir/u2.txt")];

            // 拒绝将已跟踪文件作为未跟踪文件删除
            assert!(delete_untracked_paths(&base, &git_dir, &tracked).is_err());
            assert!(base.join("dir/a.txt").exists());

            // 批量暂存 + 批量取消暂存
            let st = quick_index_paths(&base, &git_dir, true, GitAction::Stage, &tracked)?;
            assert_eq!(
                st.changes
                    .iter()
                    .filter(|c| c.side == gitspace_domain::history::Side::Index)
                    .count(),
                2
            );
            let st = quick_index_paths(&base, &git_dir, true, GitAction::Unstage, &tracked)?;
            assert_eq!(
                st.changes
                    .iter()
                    .filter(|c| c.side == gitspace_domain::history::Side::Index)
                    .count(),
                0
            );

            // 批量丢弃已跟踪修改
            let _ = quick_index_paths(&base, &git_dir, true, GitAction::DiscardFile, &tracked)?;
            assert_eq!(std::fs::read_to_string(base.join("dir/a.txt"))?, "v1\n");
            assert_eq!(std::fs::read_to_string(base.join("dir/b.txt"))?, "v1\n");

            // 批量删除未跟踪文件
            let st = delete_untracked_paths(&base, &git_dir, &untracked)?;
            assert!(st.changes.is_empty());
            assert!(!base.join("dir/u1.txt").exists());
            assert!(!base.join("dir/u2.txt").exists());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn pull_merges_diverged_branches_cleanly() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-diverged-pull-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::write(base.join("base.txt"), "base\n")?;
            run_git(&["add", "base.txt"])?;
            run_git(&["commit", "-m", "base"])?;
            let c_base = run_git(&["rev-parse", "HEAD"])?;

            // 模拟远端提交
            run_git(&["checkout", "-b", "remote-side"])?;
            std::fs::write(base.join("remote.txt"), "remote\n")?;
            run_git(&["add", "remote.txt"])?;
            run_git(&["commit", "-m", "remote commit"])?;
            let c_remote = run_git(&["rev-parse", "HEAD"])?;

            // 模拟本地分叉提交
            run_git(&["checkout", "main"])?;
            std::fs::write(base.join("local.txt"), "local\n")?;
            run_git(&["add", "local.txt"])?;
            run_git(&["commit", "-m", "local commit"])?;
            let c_local = run_git(&["rev-parse", "HEAD"])?;

            // 通过生产合并路径合入已拉取的分叉提交
            let canon = base.canonicalize()?;
            merge_fetched_oid(&canon, &c_remote, None)?;
            let merged = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad oid"))?;
            let o_base = Oid::parse(&c_base).ok_or_else(|| io::Error::other("bad base"))?;
            let o_remote = Oid::parse(&c_remote).ok_or_else(|| io::Error::other("bad remote"))?;
            let o_local = Oid::parse(&c_local).ok_or_else(|| io::Error::other("bad local"))?;
            assert!(super::super::history::ancestor(&canon, &o_base, &merged)?);
            assert!(super::super::history::ancestor(&canon, &o_remote, &merged)?);
            assert!(super::super::history::ancestor(&canon, &o_local, &merged)?);
            assert!(canon.join("remote.txt").exists());
            assert!(canon.join("local.txt").exists());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn drop_commit_removes_middle_and_head_commit() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-drop-commit-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::write(base.join("c1.txt"), "1\n")?;
            run_git(&["add", "c1.txt"])?;
            run_git(&["commit", "-m", "c1"])?;
            let c1 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad c1"))?;

            std::fs::write(base.join("c2.txt"), "2\n")?;
            run_git(&["add", "c2.txt"])?;
            run_git(&["commit", "-m", "c2"])?;
            let c2 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad c2"))?;

            std::fs::write(base.join("c3.txt"), "3\n")?;
            run_git(&["add", "c3.txt"])?;
            run_git(&["commit", "-m", "c3"])?;

            let canon = base.canonicalize()?;
            let co = gitspace_domain::CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: gitspace_domain::WorkspaceKey::fresh(),
                    common: gitspace_domain::DirectoryIdentity {
                        path: canon.join(".git"),
                        inode: 0,
                        created: None,
                    },
                },
                git_dir: canon.join(".git"),
                relative_path: PathBuf::from("."),
            };

            // 1. 删除中间提交 c2，保留 c3 的改动
            let h1 = super::super::history::read(&canon, &co, None, 10)?;
            execute_with_options(
                &canon,
                &h1,
                &Intent {
                    action: GitAction::DropCommit,
                    parameter: String::new(),
                    commit: Some(c2.clone()),
                },
                None,
                &[],
                None,
                false,
            )?;
            assert!(canon.join("c1.txt").exists());
            assert!(!canon.join("c2.txt").exists());
            assert!(canon.join("c3.txt").exists());

            // 2. 删除当前 HEAD（重放后的 c3），回退至 c1
            let h2 = super::super::history::read(&canon, &co, None, 10)?;
            let new_head = h2.oid.clone().ok_or_else(|| io::Error::other("no head"))?;
            execute_with_options(
                &canon,
                &h2,
                &Intent {
                    action: GitAction::DropCommit,
                    parameter: String::new(),
                    commit: Some(new_head),
                },
                None,
                &[],
                None,
                false,
            )?;
            let h3 = super::super::history::read(&canon, &co, None, 10)?;
            assert_eq!(h3.oid, Some(c1));
            assert!(!canon.join("c3.txt").exists());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    /// 验证 `append_gitignore` 可新建规则、去重、拒绝越界与 `.gitignore` 自身并更新状态。
    #[test]
    fn append_gitignore_creates_dedups_and_rejects_escape() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-gitignore-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<()> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(())
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::create_dir_all(base.join("logs"))?;
            std::fs::write(base.join("logs/dev.log"), "hello\n")?;
            let canon = base.canonicalize()?;
            let git_dir = canon.join(".git");

            // 拒绝越界与 .gitignore 自身
            assert!(append_gitignore(&canon, &git_dir, Path::new("../escape.log")).is_err());
            assert!(append_gitignore(&canon, &git_dir, Path::new(".gitignore")).is_err());

            // 首次写入应创建 .gitignore 并忽略目标未跟踪文件
            let st = append_gitignore(&canon, &git_dir, Path::new("logs/dev.log"))?;
            let raw = std::fs::read_to_string(canon.join(".gitignore"))?;
            assert_eq!(raw, "logs/dev.log\n");
            assert!(
                !st.changes
                    .iter()
                    .any(|c| c.path == Path::new("logs/dev.log"))
            );

            // 重复写入应去重，不产生重复行
            let _ = append_gitignore(&canon, &git_dir, Path::new("logs/dev.log"))?;
            let raw_after = std::fs::read_to_string(canon.join(".gitignore"))?;
            assert_eq!(raw_after, "logs/dev.log\n");

            // 原文件无末尾换行时应先补换行再追加
            std::fs::write(canon.join(".gitignore"), "logs/dev.log")?;
            let _ = append_gitignore(&canon, &git_dir, Path::new("tmp.out"))?;
            assert_eq!(
                std::fs::read_to_string(canon.join(".gitignore"))?,
                "logs/dev.log\ntmp.out\n"
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn discard_all_uncommitted_clears_all_changes_and_preserves_ignored() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-discard-all-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<()> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(())
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::write(base.join(".gitignore"), "node_modules/\nlocal.secret\n")?;
            std::fs::write(base.join("tracked.txt"), "base\n")?;
            std::fs::write(base.join("staged.txt"), "base\n")?;
            run_git(&["add", "-A"])?;
            run_git(&["commit", "-m", "init"])?;

            // 创建忽略目录和文件（必须完整保留）
            std::fs::create_dir_all(base.join("node_modules/pkg"))?;
            std::fs::write(base.join("node_modules/pkg/index.js"), "keep")?;
            std::fs::write(base.join("local.secret"), "keep-secret")?;

            // 创建各类未提交改动
            std::fs::write(base.join("tracked.txt"), "modified-working\n")?;
            std::fs::write(base.join("staged.txt"), "modified-staged\n")?;
            run_git(&["add", "staged.txt"])?;
            std::fs::write(base.join("staged-new.txt"), "staged-new\n")?;
            run_git(&["add", "staged-new.txt"])?;
            std::fs::create_dir_all(base.join("tmp-new/sub"))?;
            std::fs::write(base.join("tmp-new/sub/untracked.txt"), "bye\n")?;

            let canon = base.canonicalize()?;
            let git_dir = canon.join(".git");
            let status = discard_all_uncommitted(&canon, &git_dir, true)?;
            assert!(status.changes.is_empty());
            assert_eq!(
                std::fs::read_to_string(canon.join("tracked.txt"))?,
                "base\n"
            );
            assert_eq!(std::fs::read_to_string(canon.join("staged.txt"))?, "base\n");
            assert!(!canon.join("staged-new.txt").exists());
            assert!(!canon.join("tmp-new").exists());
            assert_eq!(
                std::fs::read_to_string(canon.join("node_modules/pkg/index.js"))?,
                "keep"
            );
            assert_eq!(
                std::fs::read_to_string(canon.join("local.secret"))?,
                "keep-secret"
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn discard_all_uncommitted_handles_unborn_repo_with_only_untracked() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-discard-unborn-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let out = Command::new("git")
                .current_dir(&base)
                .args(["init", "-b", "main"])
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
            }
            std::fs::write(base.join("temp.txt"), "untracked\n")?;
            let canon = base.canonicalize()?;
            let git_dir = canon.join(".git");
            let status = discard_all_uncommitted(&canon, &git_dir, false)?;
            assert!(status.changes.is_empty());
            assert!(!canon.join("temp.txt").exists());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn pull_local_state_unchanged_ignores_ahead_behind_change_and_catches_real_drift()
    -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-pull-drift-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(cwd)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            let bare = base.join("origin.git");
            std::fs::create_dir_all(&bare)?;
            run_git(&bare, &["init", "--bare", "-b", "main"])?;
            let repo = base.join("repo");
            run_git(
                &base,
                &[
                    "clone",
                    &bare.display().to_string(),
                    &repo.display().to_string(),
                ],
            )?;
            run_git(&repo, &["checkout", "-B", "main"])?;
            std::fs::write(repo.join("a.txt"), "v1\n")?;
            run_git(&repo, &["add", "a.txt"])?;
            run_git(&repo, &["commit", "-m", "v1"])?;
            run_git(&repo, &["push", "-u", "origin", "main"])?;

            let other = base.join("other");
            run_git(
                &base,
                &[
                    "clone",
                    &bare.display().to_string(),
                    &other.display().to_string(),
                ],
            )?;
            std::fs::write(other.join("a.txt"), "v2\n")?;
            run_git(&other, &["add", "a.txt"])?;
            run_git(&other, &["commit", "-m", "v2"])?;
            run_git(&other, &["push", "origin", "main"])?;
            let remote_oid = run_git(&other, &["rev-parse", "HEAD"])?;

            let canon = repo.canonicalize()?;
            let co = gitspace_domain::CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: gitspace_domain::WorkspaceKey::fresh(),
                    common: gitspace_domain::DirectoryIdentity {
                        path: canon.join(".git"),
                        inode: 0,
                        created: None,
                    },
                },
                git_dir: canon.join(".git"),
                relative_path: PathBuf::from("."),
            };
            let before = super::super::history::read(&canon, &co, None, 10)?;
            assert_eq!(before.status.ahead_behind, Some((0, 0)));

            // 模拟 fetch 更新远端跟踪引用，ahead_behind 由 (0,0) 变为 (0,1)
            let spec = fetch_refspec("origin", Some("main"), FetchScope::CurrentBranch)?;
            run_git(&canon, &["fetch", "--no-tags", "--refmap=", "origin", &spec])?;
            let now = super::super::inspect_checkout(&canon, true)?;
            let now_status = super::super::history::read_status(&canon, &co.git_dir)?;
            assert_eq!(now_status.ahead_behind, Some((0, 1)));
            assert!(pull_local_state_unchanged(&before, &now, &now_status));

            // 合并远端新提交须成功
            merge_fetched_oid(&canon, &remote_oid, None)?;
            assert_eq!(std::fs::read_to_string(canon.join("a.txt"))?, "v2\n");

            // 若本地工作区出现改动，则必须检出漂移
            std::fs::write(canon.join("a.txt"), "dirty\n")?;
            let dirty_status = super::super::history::read_status(&canon, &co.git_dir)?;
            let now_after = super::super::inspect_checkout(&canon, true)?;
            assert!(!pull_local_state_unchanged(
                &before,
                &now_after,
                &dirty_status
            ));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn fetch_scope_all_remote_branches_fetches_other_branches_and_current_only_fetches_one()
    -> io::Result<()> {
        assert_eq!(
            fetch_refspec("origin", Some("main"), FetchScope::CurrentBranch)?,
            "+refs/heads/main:refs/remotes/origin/main"
        );
        assert_eq!(
            fetch_refspec("origin", None, FetchScope::AllRemoteBranches)?,
            "+refs/heads/*:refs/remotes/origin/*"
        );
        assert!(fetch_refspec("origin", None, FetchScope::CurrentBranch).is_err());

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-fetch-scope-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(cwd)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            let bare = base.join("origin.git");
            std::fs::create_dir_all(&bare)?;
            run_git(&bare, &["init", "--bare", "-b", "main"])?;
            let repo = base.join("repo");
            run_git(
                &base,
                &[
                    "clone",
                    &bare.display().to_string(),
                    &repo.display().to_string(),
                ],
            )?;
            run_git(&repo, &["checkout", "-B", "main"])?;
            std::fs::write(repo.join("a.txt"), "v1\n")?;
            run_git(&repo, &["add", "a.txt"])?;
            run_git(&repo, &["commit", "-m", "v1"])?;
            run_git(&repo, &["push", "-u", "origin", "main"])?;

            let other = base.join("other");
            run_git(
                &base,
                &[
                    "clone",
                    &bare.display().to_string(),
                    &other.display().to_string(),
                ],
            )?;
            run_git(&other, &["checkout", "-b", "feat/new-branch"])?;
            std::fs::write(other.join("b.txt"), "b1\n")?;
            run_git(&other, &["add", "b.txt"])?;
            run_git(&other, &["commit", "-m", "b1"])?;
            run_git(&other, &["push", "origin", "feat/new-branch"])?;

            let has_remote_feat = || -> io::Result<bool> {
                Ok(Command::new("git")
                    .current_dir(&repo)
                    .args([
                        "show-ref",
                        "--verify",
                        "--quiet",
                        "refs/remotes/origin/feat/new-branch",
                    ])
                    .status()?
                    .success())
            };
            // 仅获取当前分支不应拉回其他远端新分支
            let single = fetch_refspec("origin", Some("main"), FetchScope::CurrentBranch)?;
            run_git(
                &repo,
                &["fetch", "--no-tags", "--refmap=", "origin", &single],
            )?;
            assert!(!has_remote_feat()?);

            // 获取全部远端分支必须拉回远端新建的其他分支
            let all = fetch_refspec("origin", None, FetchScope::AllRemoteBranches)?;
            run_git(&repo, &["fetch", "--no-tags", "--refmap=", "origin", &all])?;
            assert!(has_remote_feat()?);
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn cherry_pick_succeeds_with_unrelated_working_changes_and_rejects_overlapping_file()
    -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-pick-dirty-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            run_git(&["init", "-b", "main"])?;
            std::fs::write(base.join("shared.txt"), "base\n")?;
            std::fs::write(base.join("unrelated.txt"), "u1\n")?;
            run_git(&["add", "-A"])?;
            run_git(&["commit", "-m", "base"])?;

            run_git(&["checkout", "-b", "topic"])?;
            std::fs::write(base.join("picked.txt"), "picked\n")?;
            run_git(&["add", "picked.txt"])?;
            run_git(&["commit", "-m", "add picked"])?;
            let pick_1 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad oid"))?;

            std::fs::write(base.join("shared.txt"), "from-topic\n")?;
            run_git(&["add", "shared.txt"])?;
            run_git(&["commit", "-m", "touch shared"])?;
            let pick_2 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad oid"))?;

            run_git(&["checkout", "main"])?;
            // 无关文件未暂存修改 + 未跟踪文件
            std::fs::write(base.join("unrelated.txt"), "u-dirty\n")?;
            std::fs::write(base.join("local-note.txt"), "keep\n")?;

            let canon = base.canonicalize()?;
            let co = gitspace_domain::CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: gitspace_domain::WorkspaceKey::fresh(),
                    common: gitspace_domain::DirectoryIdentity {
                        path: canon.join(".git"),
                        inode: 0,
                        created: None,
                    },
                },
                git_dir: canon.join(".git"),
                relative_path: PathBuf::from("."),
            };
            let h1 = super::super::history::read(&canon, &co, None, 10)?;
            execute_with_fetch_scope(
                &canon,
                &h1,
                &Intent {
                    action: GitAction::Pick,
                    parameter: String::new(),
                    commit: Some(pick_1),
                },
                None,
                &[],
                None,
                false,
                FetchScope::CurrentBranch,
            )?;
            assert_eq!(std::fs::read_to_string(canon.join("picked.txt"))?, "picked\n");
            assert_eq!(
                std::fs::read_to_string(canon.join("unrelated.txt"))?,
                "u-dirty\n"
            );
            assert_eq!(
                std::fs::read_to_string(canon.join("local-note.txt"))?,
                "keep\n"
            );

            // 修改与 pick_2 重叠的文件，必须拒绝且不覆盖本地修改
            std::fs::write(canon.join("shared.txt"), "local-dirty\n")?;
            let h2 = super::super::history::read(&canon, &co, None, 10)?;
            let err = execute_with_fetch_scope(
                &canon,
                &h2,
                &Intent {
                    action: GitAction::Pick,
                    parameter: String::new(),
                    commit: Some(pick_2),
                },
                None,
                &[],
                None,
                false,
                FetchScope::CurrentBranch,
            );
            assert!(err.is_err());
            assert_eq!(
                std::fs::read_to_string(canon.join("shared.txt"))?,
                "local-dirty\n"
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }
}
