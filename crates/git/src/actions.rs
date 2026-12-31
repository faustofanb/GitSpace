//! 人工单仓动作。只接受已验证的固定动作参数，无自由命令入口。
use super::{delivery::checked_command_with_path, query};
use gitspace_domain::{
    Head,
    history::{
        FetchScope, GitAction, History, Intent, Oid, PullStrategy, PushOptions,
        RemoteTransferOptions, StashOptions, blockers,
    },
    policy::branch_name,
};
use std::{
    collections::BTreeMap,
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
    if !branch_name(remote) || remote.contains('/') {
        return Err(io::Error::other("远端名未登记或有歧义"));
    }
    let names = query(
        root,
        &[
            "config",
            "--local",
            "--no-includes",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^remote\..+\.url$",
        ],
    )?;
    let registered = match names.status.code() {
        Some(0) => super::remote_names(&names.stdout)?,
        Some(1) => vec![],
        _ => return Err(io::Error::other("无法读取仓库的本地远端名称")),
    };
    if !registered.iter().any(|r| r == remote) {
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
        r"^(remote\..*\.(uploadpack|receivepack|vcs|mirror)|push\.(pushoption|recursesubmodules)|credential\.helper|core\.askpass)$"
    } else {
        r"^(remote\..*\.(uploadpack|vcs|mirror)|credential\.helper|core\.askpass)$"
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
            "仓库存在受限远端传输或凭据助手配置（uploadpack/vcs/mirror/pushoption/credential.helper/core.askPass），已安全拦截",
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

/// 校验远端地址属于安全网络协议且不含命令注入或前导 `-` 主机名特征。
pub(crate) fn is_safe_remote_url(url: &str) -> bool {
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
        let after_scheme = trimmed
            .split_once("://")
            .map(|(_, r)| r)
            .unwrap_or_default();
        let authority = after_scheme.split('/').next().unwrap_or_default();
        let host_port = if let Some((userinfo, rest)) = authority.rsplit_once('@') {
            if userinfo.is_empty() || userinfo.starts_with('-') {
                return false;
            }
            rest
        } else {
            authority
        };
        let host = host_port.split(':').next().unwrap_or_default();
        return !host.is_empty() && !host.starts_with('-');
    }
    // 支持 SCP 风格 `user@host:org/repo.git`，拒绝主机名以 `-` 开头以防 SSH 选项注入。
    if let Some((left, right)) = trimmed.split_once(':')
        && !left.contains('/')
        && let Some((user, host)) = left.rsplit_once('@')
        && !user.is_empty()
        && !user.starts_with('-')
        && !host.is_empty()
        && !host.starts_with('-')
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

/// 远端传输（支持 HTTPS/HTTP/SSH 与用户全局凭据助手，按显式选项支持 `-u` 与 `--force-with-lease`，严禁无保护 `--force`）。
#[allow(clippy::too_many_arguments)]
fn transmit(
    root: &Path,
    h: &History,
    i: &Intent,
    address: &str,
    extra_path: Option<&str>,
    fetch_scope: FetchScope,
    pull_strategy: PullStrategy,
    push_options: PushOptions,
    transfer: RemoteTransferOptions,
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
        let branch = if i.action == GitAction::Fetch && fetch_scope == FetchScope::AllRemoteBranches
        {
            None
        } else {
            Some(remote_branch(h, i)?)
        };
        let refspec = fetch_refspec(remote, branch.as_deref(), fetch_scope)?;
        let mut fetch_cmd = checked_command_with_path(root, true, true, extra_path)?;
        let tags_flag = if transfer.fetch_tags {
            "--tags"
        } else {
            "--no-tags"
        };
        let prune_flag = if transfer.fetch_prune {
            "--prune"
        } else {
            "--no-prune"
        };
        fetch_cmd
            .env("GIT_ALLOW_PROTOCOL", "https:http:ssh")
            .args(net_args)
            .args([
                "fetch",
                tags_flag,
                prune_flag,
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--refmap=",
                "--",
                remote,
                &refspec,
            ]);
        perform_with_timeout(&mut fetch_cmd, super::NETWORK_TIMEOUT)?;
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
                "拉取过程中本地分支或工作区状态发生变化，已中止整合并保留现场",
            ));
        }
        return integrate_fetched_oid_with_autostash(
            root,
            oid.as_str(),
            pull_strategy,
            extra_path,
            transfer.pull_autostash,
        );
    }
    let branch = remote_branch(h, i)?;
    let oid = h
        .oid
        .as_ref()
        .ok_or_else(|| io::Error::other("当前分支尚无提交记录，无法推送"))?
        .as_str();
    let target = format!("refs/heads/{branch}");
    let force_flag = if push_options.force_with_lease {
        "--force-with-lease"
    } else {
        "--no-force"
    };
    let mut cmd = checked_command_with_path(root, true, true, extra_path)?;
    cmd.env("GIT_ALLOW_PROTOCOL", "https:http:ssh")
        .args(net_args)
        .arg("push");
    let follow_tags_flag = if transfer.push_follow_tags {
        "--follow-tags"
    } else {
        "--no-follow-tags"
    };
    if push_options.set_upstream {
        let local_check = query(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{target}^{{commit}}"),
            ],
        )?;
        if !local_check.status.success() || super::output_line(&local_check.stdout)? != oid {
            return Err(io::Error::other("本地分支在推送前发生变化，请刷新后重试"));
        }
        cmd.args([
            "-u",
            force_flag,
            follow_tags_flag,
            "--recurse-submodules=no",
            "--",
            remote,
            &format!("{target}:{target}"),
        ]);
    } else {
        cmd.args([
            force_flag,
            follow_tags_flag,
            "--recurse-submodules=no",
            "--",
            remote,
            &format!("{oid}:{target}"),
        ]);
    }
    perform_with_timeout(&mut cmd, super::NETWORK_TIMEOUT)?;
    let mut check_cmd = checked_command_with_path(root, false, true, extra_path)?;
    check_cmd
        .env("GIT_ALLOW_PROTOCOL", "https:http:ssh")
        .args(net_args)
        .args(["ls-remote", "--exit-code", "--heads", "--", remote, &target]);
    let check = super::run_child_captured(
        check_cmd,
        "ls-remote",
        16 * 1024 * 1024,
        super::NETWORK_TIMEOUT,
        None,
        None,
    )?;
    if !check.status.success() || super::output_line(&check.stdout)? != format!("{oid}\t{target}") {
        return Err(io::Error::other("远端结果待核，请勿直接重推"));
    }
    Ok(())
}

/// 按指定策略（变基或合并）将已获取的远端提交整合到当前分支（默认关闭自动储藏）。
pub(crate) fn integrate_fetched_oid(
    root: &Path,
    oid: &str,
    strategy: PullStrategy,
    extra_path: Option<&str>,
) -> io::Result<()> {
    integrate_fetched_oid_with_autostash(root, oid, strategy, extra_path, false)
}

/// 按指定策略将已获取的远端提交整合到当前分支，变基模式可按配置开启 `--autostash`。
pub(crate) fn integrate_fetched_oid_with_autostash(
    root: &Path,
    oid: &str,
    strategy: PullStrategy,
    extra_path: Option<&str>,
    autostash: bool,
) -> io::Result<()> {
    let mut cmd = checked_command_with_path(root, true, true, extra_path)?;
    match strategy {
        PullStrategy::Merge => {
            perform(cmd.args(["merge", "--no-overwrite-ignore", "--no-edit", oid]))
        }
        PullStrategy::Rebase => {
            let stash_flag = if autostash {
                "--autostash"
            } else {
                "--no-autostash"
            };
            cmd.env("GIT_EDITOR", "true");
            perform(cmd.args([
                "-c",
                "core.editor=true",
                "rebase",
                "--no-autosquash",
                stash_flag,
                "--no-update-refs",
                "--no-rebase-merges",
                oid,
            ]))
        }
    }
}

/// 将已获取的远端提交合入当前分支（可快进时自动快进，分叉时生成合并提交，冲突则中止保留现场）。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn merge_fetched_oid(
    root: &Path,
    oid: &str,
    extra_path: Option<&str>,
) -> io::Result<()> {
    integrate_fetched_oid(root, oid, PullStrategy::Merge, extra_path)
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
            if !matches!(op, "pick" | "reword" | "squash" | "fixup" | "drop") {
                return Err(action_err(format!(
                    "不支持的变基动作「{op}」（仅允许 pick/reword/squash/fixup/drop）"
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
                return Err(action_err(format!("变基计划包含重复提交：{}", oid.short())));
            }
            plan.push((op.to_owned(), oid));
        }
        if plan.len() != ids.len() || !(1..=32).contains(&plan.len()) {
            return Err(action_err("变基计划必须覆盖全部待处理提交（1 至 32 笔）"));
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

/// 仅对 Git 生成的原 pick 行按批准计划改写（仅允许 pick/reword/squash/fixup/drop）。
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
        return Err(action_err("交互式变基清单路径或现场校验未通过，已拒绝改写"));
    }
    let plan = std::env::var("GITSPACE_SEQUENCE")
        .map_err(|_| action_err("缺少已批准的交互式变基计划环境变量"))?
        .split(',')
        .map(|s| {
            let (op, raw) = s.split_once(':').unwrap_or(("pick", s));
            if !matches!(op, "pick" | "reword" | "squash" | "fixup" | "drop") {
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

/// 将提交说明映射编码为无外部依赖的 `oid:hex_utf8` 行格式（零注入与转义歧义）。
fn encode_commit_msgs(map: &BTreeMap<Oid, String>) -> String {
    let mut out = String::new();
    for (oid, msg) in map {
        out.push_str(oid.as_str());
        out.push(':');
        for b in msg.as_bytes() {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out.push('\n');
    }
    out
}

/// 解码 `GITSPACE_COMMIT_MSGS` 环境变量中的 `oid:hex_utf8` 映射。
fn decode_commit_msgs(raw: &str) -> io::Result<Vec<(Oid, String)>> {
    let mut out = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let (k, hex) = line
            .split_once(':')
            .ok_or_else(|| action_err("变基提交说明映射格式无效"))?;
        let oid = Oid::parse(k).ok_or_else(|| action_err("提交说明映射含无效 OID"))?;
        if hex.len() % 2 != 0 {
            return Err(action_err("变基提交说明编码长度异常"));
        }
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        let raw_hex = hex.as_bytes();
        let hex_val = |b: u8| -> io::Result<u8> {
            match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                b'A'..=b'F' => Ok(b - b'A' + 10),
                _ => Err(action_err("变基提交说明编码含非法字符")),
            }
        };
        let mut idx = 0;
        while idx < raw_hex.len() {
            let hi = hex_val(raw_hex[idx])?;
            let lo = hex_val(raw_hex[idx + 1])?;
            bytes.push((hi << 4) | lo);
            idx += 2;
        }
        let msg = String::from_utf8(bytes).map_err(|_| action_err("变基提交说明不是有效 UTF-8"))?;
        if msg.len() > 4096 || msg.chars().any(|c| c.is_control() && c != '\n') {
            return Err(action_err("变基提交说明含非法控制字符或超过 4096 字节"));
        }
        out.push((oid, msg));
    }
    Ok(out)
}

/// 交互式变基跨冲突自定义提交说明侧车文件名（存放于 `git_dir` 下，结束/放弃/退出时清理）。
const REBASE_MSGS_FILE: &str = "gitspace-rebase-msgs";

/// 将变基自定义提交说明编码与发起前 `HEAD` 绑定，原子写入 `<git_dir>/gitspace-rebase-msgs`（使用独占随机临时文件与 `0600` 权限）。
fn save_rebase_msgs_sidecar(git_dir: &Path, orig_head: &str, encoded: &str) -> io::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let target = git_dir.join(REBASE_MSGS_FILE);
    let content = format!("orig_head={}\n{encoded}", orig_head.trim());
    let mut attempt = 0u32;
    let tmp = loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = git_dir.join(format!(
            "{REBASE_MSGS_FILE}.tmp-{}-{nanos}-{seq}",
            std::process::id()
        ));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(content.as_bytes()).and_then(|()| f.sync_all()) {
                    let _ = std::fs::remove_file(&candidate);
                    return Err(e);
                }
                break candidate;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// 读取并校验 `<git_dir>/gitspace-rebase-msgs`（仅在普通文件、无硬链接、≤128 KiB 且 `orig-head` 匹配时生效）。
fn load_rebase_msgs_sidecar(git_dir: &Path) -> io::Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;
    let path = git_dir.join(REBASE_MSGS_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() > 128 * 1024 + 256
        || path.canonicalize()? != git_dir.canonicalize()?.join(REBASE_MSGS_FILE)
    {
        return Err(action_err("变基说明侧车文件存在硬链接、重定向或超过上限"));
    }
    let expected_head = match std::fs::read_to_string(git_dir.join("rebase-merge/orig-head")) {
        Ok(s) => s.trim().to_ascii_lowercase(),
        Err(_) => return Ok(None),
    };
    if expected_head.is_empty() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)?;
    let Some((header, rest)) = raw.split_once('\n') else {
        return Ok(None);
    };
    let Some(saved_head) = header.strip_prefix("orig_head=") else {
        return Ok(None);
    };
    if saved_head.trim().to_ascii_lowercase() != expected_head {
        return Ok(None);
    }
    if rest.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(rest.to_owned()))
    }
}

/// 清理 `<git_dir>/gitspace-rebase-msgs`（忽略不存在错误）。
fn clear_rebase_msgs_sidecar(git_dir: &Path) {
    let _ = std::fs::remove_file(git_dir.join(REBASE_MSGS_FILE));
}

/// 仅 Git 交互式变基调起。校验 `COMMIT_EDITMSG` 路径与硬链接，按 `rebase-merge/done` 末条提交写入已批准说明。
pub fn commit_msg_editor(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let root = std::env::current_dir()?;
    let git_dir = resolve_git_dir(&root)?;
    let allowed = git_dir.join("COMMIT_EDITMSG");
    let done_path = git_dir.join("rebase-merge/done");
    if path.canonicalize()? != allowed
        || !allowed.symlink_metadata()?.is_file()
        || !git_dir.join("rebase-merge/orig-head").is_file()
    {
        return Err(action_err(
            "提交说明编辑目标或变基现场校验未通过，已拒绝改写",
        ));
    }
    let meta = std::fs::symlink_metadata(&allowed)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() > 1024 * 1024
        || allowed.canonicalize()? != allowed
    {
        return Err(action_err("COMMIT_EDITMSG 存在硬链接、重定向或超过 1 MiB"));
    }
    let raw_map = match std::env::var("GITSPACE_COMMIT_MSGS") {
        Ok(s) if !s.trim().is_empty() => s,
        _ => match load_rebase_msgs_sidecar(&git_dir)? {
            Some(s) => s,
            None => return Ok(()),
        },
    };
    if raw_map.len() > 128 * 1024 {
        return Err(action_err("变基提交说明映射超出 128 KiB 上限"));
    }
    let parsed_map = decode_commit_msgs(&raw_map)?;
    if parsed_map.is_empty() {
        return Ok(());
    }
    let Ok(done_text) = std::fs::read_to_string(&done_path) else {
        return Ok(());
    };
    let Some(msg) = select_rebase_commit_msg(&done_text, &parsed_map)? else {
        return Ok(());
    };
    let trimmed = msg.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&allowed)?;
    if f.metadata()?.ino() != meta.ino() {
        return Err(action_err("COMMIT_EDITMSG 在写入前发生变化"));
    }
    let final_msg = format!("{trimmed}\n");
    f.rewind()?;
    f.write_all(final_msg.as_bytes())?;
    f.set_len(final_msg.len() as u64)?;
    f.sync_all()
}
/// 按 `rebase-merge/done` 尾部连续 `squash`/`fixup` 组（或当前非组命令）选择待写入 `COMMIT_EDITMSG` 的自定义说明。
fn select_rebase_commit_msg(
    done_text: &str,
    parsed_map: &[(Oid, String)],
) -> io::Result<Option<String>> {
    let done_cmds: Vec<&str> = done_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let Some(last_cmd) = done_cmds.last().copied() else {
        return Ok(None);
    };
    let lookup_msg = |cmd_line: &str| -> io::Result<Option<String>> {
        let mut parts = cmd_line.split_whitespace();
        let _op = parts.next();
        let Some(prefix) = parts
            .next()
            .filter(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return Ok(None);
        };
        let lower = prefix.to_ascii_lowercase();
        let mut matches = parsed_map
            .iter()
            .filter(|(oid, _)| oid.as_str().starts_with(&lower));
        let Some((_, msg)) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(action_err("变基提交说明 OID 前缀存在歧义"));
        }
        Ok(Some(msg.clone()))
    };
    let is_squash_or_fixup = |cmd_line: &str| {
        matches!(
            cmd_line.split_whitespace().next(),
            Some("squash" | "s" | "fixup" | "f")
        )
    };
    if is_squash_or_fixup(last_cmd) {
        for cmd_line in done_cmds.iter().rev() {
            if let Some(msg) = lookup_msg(cmd_line)? {
                return Ok(Some(msg));
            }
            if !is_squash_or_fixup(cmd_line) {
                break;
            }
        }
        Ok(None)
    } else {
        lookup_msg(last_cmd)
    }
}

/// 仅根据成功退出与后续实况判定结果。失败时附带脱敏后的真实原因，不重置、不自动重放。
fn perform(cmd: &mut Command) -> io::Result<()> {
    perform_with_timeout(cmd, super::LOCAL_WRITE_TIMEOUT)
}

/// 带硬超时与僵尸进程回收的 Git 执行入口（复用 `run_child_captured`）。
fn perform_with_timeout(cmd: &mut Command, timeout: std::time::Duration) -> io::Result<()> {
    let mut owned = Command::new(cmd.get_program());
    owned.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        owned.current_dir(dir);
    }
    owned.env_clear();
    for (k, v) in cmd.get_envs() {
        if let Some(val) = v {
            owned.env(k, val);
        }
    }
    owned.stdin(Stdio::null());
    let out = super::run_child_captured(owned, "执行", 16 * 1024 * 1024, timeout, None, None)?;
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

/// 单仓受控动作执行的汇总选项，替代多层递增的 `execute_with_*` 包装函数。
#[derive(Clone, Debug, Default)]
pub struct ExecuteOptions<'a> {
    /// 已核对的远端传输地址（仅 `Fetch` / `Pull` / `Push` 使用）。
    pub address: Option<&'a str>,
    /// 拣选或变基提交顺序。
    pub order: &'a [Oid],
    /// 安全工具链 `PATH` 覆盖。
    pub extra_path: Option<&'a str>,
    /// 用户确认后允许强制移除脏工作树。
    pub force_worktree: bool,
    /// 远端获取/拉取分支同步范围。
    pub fetch_scope: FetchScope,
    /// 拉取整合策略。
    pub pull_strategy: PullStrategy,
    /// 推送扩展选项。
    pub push_options: PushOptions,
    /// 远端传输开关（`--prune` / `--tags` / `--autostash` / `--follow-tags`）。
    pub transfer: RemoteTransferOptions,
    /// 储藏选项。
    pub stash_options: Option<&'a StashOptions>,
    /// 交互式变基逐笔说明覆盖。
    pub rebase_messages: Option<&'a BTreeMap<Oid, String>>,
}

/// 分派从预览得到的单一意图（兼容性包装，不注入额外工具链 `PATH`）。
pub fn execute(
    root: &Path,
    h: &History,
    i: &Intent,
    address: Option<&str>,
    order: &[Oid],
) -> io::Result<()> {
    execute_with(
        root,
        h,
        i,
        ExecuteOptions {
            address,
            order,
            ..ExecuteOptions::default()
        },
    )
}

/// 分派从预览得到的单一意图，通过 `ExecuteOptions` 传递同步、推送、储藏及变基说明覆盖选项。
pub fn execute_with(
    root: &Path,
    h: &History,
    i: &Intent,
    opts: ExecuteOptions<'_>,
) -> io::Result<()> {
    let address = opts.address;
    let order = opts.order;
    let extra_path = opts.extra_path;
    let force_worktree = opts.force_worktree;
    let fetch_scope = opts.fetch_scope;
    let pull_strategy = opts.pull_strategy;
    let push_options = opts.push_options;
    let default_stash = StashOptions::default();
    let stash_options = opts.stash_options.unwrap_or(&default_stash);
    let empty_msgs = BTreeMap::new();
    let rebase_messages = opts.rebase_messages.unwrap_or(&empty_msgs);
    use GitAction::*;
    let dot_git = root.join(".git");
    let valid_checkout =
        dot_git == h.checkout.git_dir || (dot_git.is_file() && h.checkout.git_dir.is_dir());
    let mut reasons = blockers(h, i);
    if i.action == SaveStash && stash_options.include_untracked {
        let has_untracked = h
            .status
            .changes
            .iter()
            .any(|c| c.side == gitspace_domain::history::Side::New);
        if has_untracked {
            reasons.retain(|r| r != gitspace_domain::history::NO_TRACKED_STASH_REASON);
        }
    }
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
            | SaveStash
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
                pull_strategy,
                push_options,
                opts.transfer,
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
        Pick => {
            if order.is_empty() {
                vec!["cherry-pick", "--no-edit", selected()?]
            } else {
                let mut cp_args = vec!["cherry-pick", "--no-edit"];
                cp_args.extend(order.iter().map(Oid::as_str));
                cp_args
            }
        }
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
        SaveStash => {
            let mut stash_args = vec!["stash", "push"];
            if stash_options.include_untracked {
                stash_args.push("-u");
            }
            if stash_options.keep_index {
                stash_args.push("--keep-index");
            }
            let msg = stash_options.message.trim();
            if !msg.is_empty() {
                if msg.len() > 200 || msg.chars().any(char::is_control) {
                    return Err(action_err("储藏说明不能包含控制字符且最多 200 字节"));
                }
                stash_args.push("-m");
                stash_args.push(msg);
            }
            // `git stash push` 内部调用 clean/reset 时会使用魔法 pathspec `:/`（含与不含 `-u` 均受影响），
            // 若保留全局 `--literal-pathspecs` 会报退出码 128；此子命令不接受用户 pathspec。
            cmd.args(stash_args);
            let mut stash_cmd = crate::strip_literal_pathspecs(&cmd);
            return perform(&mut stash_cmd);
        }
        ApplyStash => vec!["stash", "apply", name],
        PopStash => vec!["stash", "pop", name],
        DropStash => vec!["stash", "drop", name],
        WorktreeAdd => {
            let (rel, branch) = name
                .split_once('|')
                .ok_or_else(|| action_err("新建工作树参数格式无效（应为 路径|分支）"))?;
            let rel = rel.trim();
            if rel.ends_with('/')
                || rel.ends_with("/.")
                || !gitspace_domain::history::work_path(Path::new(rel))
            {
                return Err(action_err("工作树目标路径无效或越界"));
            }
            let rel_clean: PathBuf = Path::new(rel).components().collect();
            if !gitspace_domain::history::work_path(&rel_clean) {
                return Err(action_err("工作树目标路径无效或越界"));
            }
            let root_canon = root.canonicalize()?;
            let target = root.join(&rel_clean);
            let mut cur = target.parent();
            while let Some(dir) = cur {
                if !dir.starts_with(root) {
                    return Err(action_err("工作树目标路径超出仓库根目录"));
                }
                if dir == root {
                    break;
                }
                match std::fs::symlink_metadata(dir) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(action_err("工作树目标路径父目录包含符号链接，已拒绝创建"));
                        }
                        let canon = dir.canonicalize()?;
                        if !canon.starts_with(&root_canon) {
                            return Err(action_err("工作树目标路径超出仓库根目录"));
                        }
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        cur = dir.parent();
                    }
                    Err(e) => return Err(e),
                }
            }
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if meta.file_type().is_symlink() {
                    return Err(action_err("工作树目标路径已存在符号链接"));
                }
                if !target.canonicalize()?.starts_with(&root_canon) {
                    return Err(action_err("工作树目标路径超出仓库根目录"));
                }
            }
            let mut wt_cmd = checked_command_with_path(root, false, false, extra_path)?;
            let target_str = target
                .to_str()
                .ok_or_else(|| action_err("工作树目标路径不是有效的 UTF-8"))?;
            wt_cmd.args(["worktree", "add", "-b", branch.trim(), "--", target_str]);
            if let Some(base) = i.commit.as_ref() {
                wt_cmd.arg(base.as_str());
            }
            return perform(&mut wt_cmd);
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
            let exe = std::env::current_exe()?;
            let needs_msg_editor = !rebase_messages.is_empty()
                || sequence.contains("reword:")
                || sequence.contains("squash:");
            cmd.env(
                "GIT_SEQUENCE_EDITOR",
                r#""$GITSPACE_EXECUTABLE" --gitspace-sequence"#,
            )
            .env("GITSPACE_EXECUTABLE", &exe)
            .env("GITSPACE_SEQUENCE", &sequence);
            let rebase_git_dir = resolve_git_dir(root)?;
            if needs_msg_editor {
                let encoded = encode_commit_msgs(rebase_messages);
                if !encoded.is_empty() {
                    if let Ok((_, Some(orig_head), _)) = super::head_status(root) {
                        save_rebase_msgs_sidecar(&rebase_git_dir, &orig_head, &encoded)?;
                    }
                } else {
                    clear_rebase_msgs_sidecar(&rebase_git_dir);
                }
                cmd.env(
                    "GIT_EDITOR",
                    r#""$GITSPACE_EXECUTABLE" --gitspace-commit-msg"#,
                )
                .env("GITSPACE_COMMIT_MSGS", encoded);
            } else {
                clear_rebase_msgs_sidecar(&rebase_git_dir);
            }
            let res = perform(cmd.args([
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
            ]));
            if super::history::active_operation_kind(&rebase_git_dir)
                .ok()
                .flatten()
                .is_none()
            {
                clear_rebase_msgs_sidecar(&rebase_git_dir);
            }
            return res;
        }
    };
    perform(cmd.args(args))
}

/// 进行中 Git 操作（变基/合并/拣选/还原/序列/二分）的受控恢复动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationAction {
    /// 继续完成当前进行中的操作（要求已无未解决冲突）。
    Continue,
    /// 在拣选/还原结果为空时显式保留空提交并继续（若队列仍有后续提交则一并推进）。
    ContinueAllowEmpty,
    /// 跳过当前阻塞或空变更提交（适用于变基、拣选、还原、应用补丁与序列操作）。
    Skip,
    /// 中止当前操作并还原到操作前现场（二分定位为退出二分）。
    Abort,
    /// 退出操作状态标记并保留当前工作区与暂存区内容（`--quit`）。
    Quit,
}

/// 某类进行中 Git 操作支持的恢复动作集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperationCapabilities {
    /// 是否支持继续（`--continue`）。
    pub can_continue: bool,
    /// 在结果为空时是否支持保留空提交继续（`git commit --allow-empty`）。
    pub can_allow_empty: bool,
    /// 是否支持跳过当前提交（`--skip`）。
    pub can_skip: bool,
    /// 是否支持中止/退出（`--abort` / `bisect reset`）。
    pub can_abort: bool,
    /// 是否支持仅清理状态标记并保留修改（`--quit`）。
    pub can_quit: bool,
}

/// 按稳定操作枚举返回支持的恢复动作集合。
pub fn operation_capabilities_for_kind(
    kind: gitspace_domain::history::GitOperationKind,
) -> OperationCapabilities {
    use gitspace_domain::history::GitOperationKind::*;
    match kind {
        CherryPick | Revert | Sequencer => OperationCapabilities {
            can_continue: true,
            can_allow_empty: true,
            can_skip: true,
            can_abort: true,
            can_quit: true,
        },
        Rebase | RebaseApply => OperationCapabilities {
            can_continue: true,
            can_allow_empty: false,
            can_skip: true,
            can_abort: true,
            can_quit: true,
        },
        Merge => OperationCapabilities {
            can_continue: true,
            can_allow_empty: false,
            can_skip: false,
            can_abort: true,
            can_quit: true,
        },
        Bisect => OperationCapabilities {
            can_continue: false,
            can_allow_empty: false,
            can_skip: false,
            can_abort: true,
            can_quit: false,
        },
    }
}

/// 返回指定进行中 Git 操作类型（兼容新旧中文标签及机器键名）支持的恢复动作集合。
pub fn operation_capabilities(op: &str) -> OperationCapabilities {
    match gitspace_domain::history::GitOperationKind::from_legacy_label(op) {
        Some(kind) => operation_capabilities_for_kind(kind),
        None => OperationCapabilities {
            can_continue: false,
            can_allow_empty: false,
            can_skip: false,
            can_abort: false,
            can_quit: false,
        },
    }
}

/// 根据 `sequencer/todo` 判定当前序列操作属于 `revert` 还是 `cherry-pick`。
fn sequencer_subcommand(git_dir: &Path) -> &'static str {
    let todo_path = git_dir.join("sequencer/todo");
    let is_revert = std::fs::read_to_string(&todo_path)
        .ok()
        .and_then(|txt| {
            txt.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| l == "revert" || l.starts_with("revert "))
        })
        .unwrap_or(false);
    if is_revert { "revert" } else { "cherry-pick" }
}

/// 受控执行进行中 Git 操作的继续、保留空提交继续、跳过、放弃或保留修改并退出。
pub fn control_operation(
    root: &Path,
    git_dir: &Path,
    action: OperationAction,
    extra_path: Option<&str>,
) -> io::Result<String> {
    if let Some(lock) = super::history::detect_lock_info(root, git_dir)? {
        return Err(action_err(format!(
            "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理（GitSpace 不会自动删除锁文件）",
            lock.file_name
        )));
    }
    let Some(kind) = super::history::active_operation_kind(git_dir)? else {
        return Ok("当前仓库已无进行中的 Git 操作".into());
    };
    let op = kind.label();
    let caps = operation_capabilities_for_kind(kind);

    if matches!(
        action,
        OperationAction::Continue | OperationAction::ContinueAllowEmpty
    ) {
        let status = super::history::read_status(root, git_dir)?;
        if status
            .changes
            .iter()
            .any(|c| c.side == gitspace_domain::history::Side::Conflict)
        {
            return Err(action_err("尚有未解决的代码冲突，请先逐个解决后再继续"));
        }
        if action == OperationAction::ContinueAllowEmpty {
            if !caps.can_allow_empty {
                return Err(action_err(format!("{op}操作不支持「保留空提交」")));
            }
            if status
                .operation_detail
                .as_ref()
                .is_some_and(|d| d.has_staged_changes)
                || status
                    .changes
                    .iter()
                    .any(|c| c.side == gitspace_domain::history::Side::Index)
            {
                return Err(action_err(
                    "暂存区已有变更，请直接使用「继续」而非「保留空提交」",
                ));
            }
            let mut commit_cmd = checked_command_with_path(root, true, true, extra_path)?;
            commit_cmd.env("GIT_EDITOR", "true").args([
                "-c",
                "core.editor=true",
                "commit",
                "--allow-empty",
                "--no-edit",
            ]);
            perform(&mut commit_cmd)?;
            if let Some(next_kind) = super::history::active_operation_kind(git_dir)? {
                let subcmd = match next_kind {
                    gitspace_domain::history::GitOperationKind::Revert => "revert",
                    gitspace_domain::history::GitOperationKind::Sequencer => {
                        sequencer_subcommand(git_dir)
                    }
                    _ => "cherry-pick",
                };
                let mut cont_cmd = checked_command_with_path(root, true, true, extra_path)?;
                cont_cmd.env("GIT_EDITOR", "true").args([
                    "-c",
                    "core.editor=true",
                    subcmd,
                    "--continue",
                ]);
                perform(&mut cont_cmd)?;
            }
            let remaining = super::history::active_operation_kind(git_dir)?;
            return Ok(match remaining {
                None => format!("已保留空提交并完成{op}"),
                Some(next) => format!(
                    "已保留空提交并继续{op}，当前仍处于{}中，请继续处理下一笔提交",
                    next.label()
                ),
            });
        }
    }

    let flag = match action {
        OperationAction::Continue => "--continue",
        OperationAction::ContinueAllowEmpty => "--continue",
        OperationAction::Skip => "--skip",
        OperationAction::Abort => "--abort",
        OperationAction::Quit => "--quit",
    };

    let args: Vec<&str> = match kind {
        gitspace_domain::history::GitOperationKind::Rebase => vec!["rebase", flag],
        gitspace_domain::history::GitOperationKind::RebaseApply => {
            let is_am = git_dir.join("rebase-apply/applying").try_exists()?;
            if is_am {
                vec!["am", flag]
            } else {
                vec!["rebase", flag]
            }
        }
        gitspace_domain::history::GitOperationKind::Merge => {
            if action == OperationAction::Skip {
                return Err(action_err(
                    "合并操作不支持「跳过」，请选择继续、放弃或保留修改并退出",
                ));
            }
            vec!["merge", flag]
        }
        gitspace_domain::history::GitOperationKind::CherryPick => vec!["cherry-pick", flag],
        gitspace_domain::history::GitOperationKind::Revert => vec!["revert", flag],
        gitspace_domain::history::GitOperationKind::Sequencer => {
            vec![sequencer_subcommand(git_dir), flag]
        }
        gitspace_domain::history::GitOperationKind::Bisect => {
            if action != OperationAction::Abort {
                return Err(action_err("二分定位仅支持「退出二分」"));
            }
            vec!["bisect", "reset"]
        }
    };

    let is_forward = matches!(action, OperationAction::Continue | OperationAction::Skip);
    let mut cmd = if is_forward {
        let mut c = checked_command_with_path(root, true, true, extra_path)?;
        if kind == gitspace_domain::history::GitOperationKind::Rebase
            && action == OperationAction::Continue
            && git_dir.join(REBASE_MSGS_FILE).is_file()
        {
            let exe = std::env::current_exe()?;
            c.env(
                "GIT_EDITOR",
                r#""$GITSPACE_EXECUTABLE" --gitspace-commit-msg"#,
            )
            .env("GITSPACE_EXECUTABLE", exe);
        } else {
            c.env("GIT_EDITOR", "true").args(["-c", "core.editor=true"]);
        }
        c
    } else {
        checked_command_with_path(root, false, false, None)?
    };
    if let Err(err) = perform(cmd.args(args)) {
        if action == OperationAction::Continue {
            let raw = err.to_string();
            let lower = raw.to_ascii_lowercase();
            if lower.contains("previous cherry-pick is now empty")
                || lower.contains("nothing to commit")
                || lower.contains("allow-empty")
                || lower.contains("would result in an empty commit")
            {
                return Err(action_err(format!(
                    "当前{op}提交没有新增变更（结果为空），可选择「跳过当前提交」或「保留空提交」。原始信息：{raw}"
                )));
            }
        }
        return Err(err);
    }

    let remaining = super::history::active_operation_kind(git_dir)?;
    if remaining.is_none() || matches!(action, OperationAction::Abort | OperationAction::Quit) {
        clear_rebase_msgs_sidecar(git_dir);
    }
    let msg = match (action, remaining) {
        (OperationAction::Continue | OperationAction::ContinueAllowEmpty, None) => {
            format!("已完成{op}")
        }
        (OperationAction::Continue | OperationAction::ContinueAllowEmpty, Some(next)) => {
            format!(
                "已继续{op}，当前仍处于{}中，请继续处理下一笔提交",
                next.label()
            )
        }
        (OperationAction::Skip, None) => format!("已跳过当前{op}提交，操作已结束"),
        (OperationAction::Skip, Some(next)) => {
            format!(
                "已跳过当前{op}提交，当前仍处于{}中，请继续处理下一笔提交",
                next.label()
            )
        }
        (OperationAction::Abort, None) => {
            if kind == gitspace_domain::history::GitOperationKind::Bisect {
                "已退出二分定位".to_owned()
            } else {
                format!("已放弃{op}并恢复操作前状态")
            }
        }
        (OperationAction::Abort, Some(next)) => {
            format!("已执行放弃，当前仍处于{}中", next.label())
        }
        (OperationAction::Quit, None) => format!("已保留当前修改并退出{op}"),
        (OperationAction::Quit, Some(next)) => {
            format!("已执行退出，当前仍处于{}中", next.label())
        }
    };
    Ok(msg)
}

/// 创建一次储藏（可含未跟踪文件）并返回新建储藏的精确对象名（无改动时返回 `None`）。
pub fn stash_push_with_oid(
    root: &Path,
    message: &str,
    include_untracked: bool,
    keep_index: bool,
) -> io::Result<Option<Oid>> {
    let msg = message.trim();
    if msg.len() > 200 || msg.chars().any(char::is_control) {
        return Err(action_err("储藏说明不能包含控制字符且最多 200 字节"));
    }
    let read_top = || -> Option<Oid> {
        let out = query(root, &["rev-parse", "--verify", "refs/stash"]).ok()?;
        out.status
            .success()
            .then(|| super::output_line(&out.stdout).ok().and_then(Oid::parse))
            .flatten()
    };
    let before = read_top();
    let mut cmd = checked_command_with_path(root, false, true, None)?;
    cmd.args(["stash", "push"]);
    if include_untracked {
        cmd.arg("-u");
    }
    if keep_index {
        cmd.arg("--keep-index");
    }
    if !msg.is_empty() {
        cmd.args(["-m", msg]);
    }
    let mut stash_cmd = crate::strip_literal_pathspecs(&cmd);
    perform(&mut stash_cmd)?;
    let after = read_top();
    if after != before { Ok(after) } else { Ok(None) }
}

/// 在指定工作树按储藏对象名查找对应 `stash@{N}` 选择器并恢复（优先 `--index` 保留暂存分离，冲突时安全保留储藏）。
pub fn stash_pop_by_oid(root: &Path, target: &Oid) -> io::Result<()> {
    let out = query(root, &["stash", "list", "--format=%gd%x00%H"])?;
    if !out.status.success() {
        return Err(action_err("读取储藏列表失败"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let selector = text
        .lines()
        .find_map(|line| {
            let (sel, oid) = line.split_once('\0')?;
            (Oid::parse(oid.trim()).as_ref() == Some(target)).then(|| sel.trim().to_owned())
        })
        .ok_or_else(|| action_err("未找到本次自动创建的储藏对象"))?;
    match perform(
        checked_command_with_path(root, false, false, None)?
            .args(["stash", "apply", "--index", &selector]),
    ) {
        Ok(()) => {
            perform(
                checked_command_with_path(root, false, false, None)?
                    .args(["stash", "drop", &selector]),
            )?;
            Ok(())
        }
        Err(index_err) => {
            let git_dir = resolve_git_dir(root)?;
            let has_conflict = super::history::read_status(root, &git_dir)
                .map(|s| {
                    s.changes
                        .iter()
                        .any(|c| c.side == gitspace_domain::history::Side::Conflict)
                })
                .unwrap_or(false);
            if has_conflict {
                return Err(index_err);
            }
            perform(
                checked_command_with_path(root, false, false, None)?
                    .args(["stash", "apply", &selector]),
            )?;
            perform(
                checked_command_with_path(root, false, false, None)?
                    .args(["stash", "drop", &selector]),
            )?;
            Ok(())
        }
    }
}

/// 按绝对目标目录创建新工作树与分支（供主检出未提交变更迁移使用）。
pub fn worktree_add_abs(primary_root: &Path, branch: &str, target_abs: &Path) -> io::Result<()> {
    if !branch_name(branch) {
        return Err(action_err("新分支名称无效"));
    }
    let target_str = target_abs
        .to_str()
        .ok_or_else(|| action_err("工作树目标路径不是有效的 UTF-8"))?;
    perform(
        checked_command_with_path(primary_root, false, false, None)?
            .args(["worktree", "add", "-b", branch, "--", target_str]),
    )
}

/// 单文件受控冲突处置：`ours` / `theirs` 自动兼容删除/修改冲突（选已删侧执行 `git rm -f`），`delete` 强制删除并标记解决，`mark` 仅在无冲突标记后暂存。
pub fn resolve_conflict(root: &Path, path: &Path, mode: &str) -> io::Result<()> {
    if !gitspace_domain::history::work_path(path) {
        return Err(action_err("冲突文件路径越界或非法"));
    }
    let rel = path
        .to_str()
        .ok_or_else(|| action_err("冲突文件路径不是有效的 UTF-8"))?;
    let stages = super::review::unmerged(root, path)?;
    match mode {
        "delete" => perform(
            checked_command_with_path(root, false, false, None)?
                .args(["rm", "-f", "--"])
                .arg(path),
        ),
        "ours" | "theirs" => {
            let (stage_idx, flag) = if mode == "ours" {
                (1, "--ours")
            } else {
                (2, "--theirs")
            };
            if stages[stage_idx].is_none() {
                perform(
                    checked_command_with_path(root, false, false, None)?
                        .args(["rm", "-f", "--"])
                        .arg(path),
                )
            } else {
                perform(
                    checked_command_with_path(root, false, false, None)?
                        .args(["checkout", flag, "--", rel]),
                )?;
                perform(
                    checked_command_with_path(root, false, false, None)?.args(["add", "--", rel]),
                )
            }
        }
        "mark" => {
            let full = root.join(path);
            let meta = std::fs::symlink_metadata(&full)?;
            if !meta.file_type().is_file() || meta.file_type().is_symlink() {
                return Err(io::Error::other("冲突目标不是普通文件或为符号链接"));
            }
            if meta.len() > 2 * 1024 * 1024 {
                return Err(io::Error::other("文件超过 2 MiB，请人工确认"));
            }
            let root_canon = root.canonicalize()?;
            let full_canon = full.canonicalize()?;
            if !full_canon.starts_with(&root_canon) {
                return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
            }
            let bytes = std::fs::read(&full_canon)?;
            if bytes.len() > 2 * 1024 * 1024 {
                return Err(io::Error::other("文件超过 2 MiB，请人工确认"));
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| io::Error::other("非 UTF-8 文件，无法自动检查冲突标记"))?;
            if gitspace_domain::review::has_any_conflict_marker(text) {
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
    if let Some(lock) = super::history::detect_lock_info(root, git_dir)? {
        return Err(io::Error::other(format!(
            "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再操作",
            lock.file_name
        )));
    }
    if super::history::active_operation_kind(git_dir)?
        == Some(gitspace_domain::history::GitOperationKind::Bisect)
    {
        return Err(io::Error::other("仓库正处于二分定位中，请先处理当前操作"));
    }
    let conflict_err = "存在未解决的代码冲突，请先使用冲突解决工具处理并标记已解决";
    match action {
        Stage | Unstage => {
            if let Some(c) = change {
                if c.side == gitspace_domain::history::Side::Conflict {
                    return Err(action_err(conflict_err));
                }
                if super::review::is_unmerged_path(root, &c.path)?
                    || c.previous
                        .as_deref()
                        .map(|p| super::review::is_unmerged_path(root, p))
                        .transpose()?
                        .unwrap_or(false)
                {
                    return Err(action_err(conflict_err));
                }
            }
        }
        StageAll | UnstageAll => {
            let st = super::history::read_status(root, git_dir)?;
            if st
                .changes
                .iter()
                .any(|c| c.side == gitspace_domain::history::Side::Conflict)
            {
                return Err(action_err(conflict_err));
            }
        }
        _ => {}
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
    if paths.is_empty() {
        return super::history::read_status_after_filter_check(root, git_dir, None);
    }
    if let Some(lock) = super::history::detect_lock_info(root, git_dir)? {
        return Err(io::Error::other(format!(
            "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再操作",
            lock.file_name
        )));
    }
    if super::history::active_operation_kind(git_dir)?
        == Some(gitspace_domain::history::GitOperationKind::Bisect)
    {
        return Err(io::Error::other("仓库正处于二分定位中，请先处理当前操作"));
    }
    if matches!(action, Stage | Unstage | DiscardFile) {
        let st = super::history::read_status(root, git_dir)?;
        let conflict_paths: std::collections::BTreeSet<&Path> = st
            .changes
            .iter()
            .filter(|c| c.side == gitspace_domain::history::Side::Conflict)
            .map(|c| c.path.as_path())
            .collect();
        if paths.iter().any(|p| conflict_paths.contains(p.as_path())) {
            return Err(action_err(
                "存在未解决的代码冲突，请先使用冲突解决工具处理并标记已解决",
            ));
        }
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
    if let Some(lock) = super::history::detect_lock_info(root, git_dir)? {
        return Err(io::Error::other(format!(
            "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理",
            lock.file_name
        )));
    }
    if let Some(kind) = super::history::active_operation_kind(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {} 中，请先处理当前操作",
            kind.label()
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
    if let Some(lock) = super::history::detect_lock_info(root, git_dir)? {
        return Err(io::Error::other(format!(
            "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理",
            lock.file_name
        )));
    }
    if let Some(kind) = super::history::active_operation_kind(git_dir)? {
        return Err(io::Error::other(format!(
            "仓库正处于 {} 中，请先处理当前操作",
            kind.label()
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
        // 拒绝软链并采用同目录临时文件 + fsync + 原子重命名写入，避免崩溃截断 .gitignore。
        if let Ok(meta) = std::fs::symlink_metadata(&ignore_path)
            && meta.file_type().is_symlink()
        {
            return Err(action_err("拒绝写入符号链接 .gitignore"));
        }
        use std::io::Write as _;
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = root.join(format!(".gitignore.tmp-{}-{seq}", std::process::id()));
        let mut tmp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        let write_res = (|| -> io::Result<()> {
            tmp.write_all(content.as_bytes())?;
            tmp.sync_all()?;
            drop(tmp);
            std::fs::rename(&tmp_path, &ignore_path)?;
            #[cfg(unix)]
            if let Ok(dir) = std::fs::File::open(root) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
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
    // 在执行破坏性 `reset --hard` 前先预检全部未跟踪条目，防止嵌套子仓/越界路径导致半丢弃态。
    let pre_untracked: Vec<PathBuf> = current
        .changes
        .iter()
        .filter(|c| c.side == gitspace_domain::history::Side::New)
        .map(|c| c.path.clone())
        .collect();
    if !pre_untracked.is_empty() {
        let root_canon = root.canonicalize()?;
        for rel in &pre_untracked {
            if !gitspace_domain::history::work_path(rel) {
                return Err(io::Error::other(format!(
                    "未跟踪路径越界或非法，已取消丢弃：{}",
                    rel.display()
                )));
            }
            let target = root.join(rel);
            if let Some(parent) = target.parent() {
                let parent_canon = parent.canonicalize()?;
                if !parent_canon.starts_with(&root_canon) {
                    return Err(io::Error::other(format!(
                        "未跟踪父目录超出仓库根目录，已取消丢弃：{}",
                        rel.display()
                    )));
                }
            }
            let meta = std::fs::symlink_metadata(&target)?;
            if meta.file_type().is_dir() && target.join(".git").symlink_metadata().is_ok() {
                return Err(io::Error::other(format!(
                    "未跟踪目录包含嵌套 Git 仓库，已取消丢弃：{}",
                    rel.display()
                )));
            }
            if !(meta.file_type().is_file() || meta.file_type().is_symlink()) {
                return Err(io::Error::other(format!(
                    "未跟踪条目不是普通文件或符号链接，已取消丢弃：{}",
                    rel.display()
                )));
            }
        }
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
        assert!(!is_safe_remote_url(
            "ssh://-oProxyCommand=id@example.com/repo.git"
        ));
        assert!(!is_safe_remote_url("ssh://@example.com/repo.git"));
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
            execute_with(
                &canon,
                &h1,
                &Intent {
                    action: GitAction::DropCommit,
                    parameter: String::new(),
                    commit: Some(c2.clone()),
                },
                ExecuteOptions::default(),
            )?;
            assert!(canon.join("c1.txt").exists());
            assert!(!canon.join("c2.txt").exists());
            assert!(canon.join("c3.txt").exists());

            // 2. 删除当前 HEAD（重放后的 c3），回退至 c1
            let h2 = super::super::history::read(&canon, &co, None, 10)?;
            let new_head = h2.oid.clone().ok_or_else(|| io::Error::other("no head"))?;
            execute_with(
                &canon,
                &h2,
                &Intent {
                    action: GitAction::DropCommit,
                    parameter: String::new(),
                    commit: Some(new_head),
                },
                ExecuteOptions::default(),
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
            run_git(
                &canon,
                &["fetch", "--no-tags", "--refmap=", "origin", &spec],
            )?;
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
            execute_with(
                &canon,
                &h1,
                &Intent {
                    action: GitAction::Pick,
                    parameter: String::new(),
                    commit: Some(pick_1),
                },
                ExecuteOptions::default(),
            )?;
            assert_eq!(
                std::fs::read_to_string(canon.join("picked.txt"))?,
                "picked\n"
            );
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
            let err = execute_with(
                &canon,
                &h2,
                &Intent {
                    action: GitAction::Pick,
                    parameter: String::new(),
                    commit: Some(pick_2),
                },
                ExecuteOptions::default(),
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

    #[test]
    fn control_operation_handles_empty_cherry_pick_conflicts_rebase_and_guards() -> io::Result<()> {
        let base = std::env::temp_dir().join(format!(
            "gitspace-ctrl-op-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let res = (|| -> io::Result<()> {
            std::fs::create_dir_all(&base)?;
            let run_git = |args: &[&str]| -> io::Result<std::process::Output> {
                Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "Tester")
                    .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                    .env("GIT_COMMITTER_NAME", "Tester")
                    .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args([
                        "-c",
                        "commit.gpgSign=false",
                        "-c",
                        "core.hooksPath=/dev/null",
                    ])
                    .args(args)
                    .output()
            };
            let ok_git = |args: &[&str]| -> io::Result<String> {
                let out = run_git(args)?;
                if !out.status.success() {
                    return Err(io::Error::other(format!(
                        "git {args:?} failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    )));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };

            ok_git(&["init", "-b", "main"])?;
            ok_git(&["config", "user.name", "Tester"])?;
            ok_git(&["config", "user.email", "tester@example.invalid"])?;
            ok_git(&["config", "commit.gpgSign", "false"])?;
            std::fs::write(base.join("shared.txt"), "base\n")?;
            std::fs::write(base.join("other.txt"), "o1\n")?;
            ok_git(&["add", "-A"])?;
            ok_git(&["commit", "-m", "base"])?;
            let canon = base.canonicalize()?;
            let git_dir = canon.join(".git");

            // 空 sequencer 目录不应误报进行中操作
            std::fs::create_dir_all(git_dir.join("sequencer"))?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);
            let _ = std::fs::remove_dir(git_dir.join("sequencer"));

            // 1. 构造空 cherry-pick（CHERRY_PICK_HEAD 存在但 0 条变更）
            let head_oid = ok_git(&["rev-parse", "HEAD"])?;
            let start_empty_pick = || -> io::Result<()> {
                ok_git(&["reset", "--hard", &head_oid])?;
                std::fs::write(git_dir.join("CHERRY_PICK_HEAD"), format!("{head_oid}\n"))?;
                Ok(())
            };

            start_empty_pick()?;
            assert_eq!(
                super::super::history::active_operation(&git_dir)?.as_deref(),
                Some("拣选")
            );
            let cont_err = control_operation(&canon, &git_dir, OperationAction::Continue, None);
            assert!(cont_err.is_err());
            let _ = control_operation(&canon, &git_dir, OperationAction::Skip, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);

            start_empty_pick()?;
            let _ = control_operation(&canon, &git_dir, OperationAction::Abort, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);

            start_empty_pick()?;
            let _ = control_operation(&canon, &git_dir, OperationAction::Quit, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);

            // 2. 冲突 cherry-pick：验证未解决冲突拦截 Continue、quick_index 分流、解决后 Continue 成功、Abort 还原
            ok_git(&["checkout", "-b", "topic"])?;
            std::fs::write(canon.join("shared.txt"), "topic-val\n")?;
            ok_git(&["add", "shared.txt"])?;
            ok_git(&["commit", "-m", "topic change"])?;
            let topic_oid = ok_git(&["rev-parse", "HEAD"])?;

            ok_git(&["checkout", "main"])?;
            std::fs::write(canon.join("shared.txt"), "main-val\n")?;
            ok_git(&["add", "shared.txt"])?;
            ok_git(&["commit", "-m", "main change"])?;
            let main_oid = ok_git(&["rev-parse", "HEAD"])?;

            let cp = run_git(&["cherry-pick", &topic_oid])?;
            assert!(!cp.status.success());
            assert_eq!(
                super::super::history::active_operation(&git_dir)?.as_deref(),
                Some("拣选")
            );
            assert!(control_operation(&canon, &git_dir, OperationAction::Continue, None).is_err());
            // 拣选冲突期间允许暂存普通文件、拒绝直接暂存冲突文件
            std::fs::write(canon.join("other.txt"), "o2\n")?;
            let _ = quick_index(
                &canon,
                &git_dir,
                true,
                GitAction::Stage,
                Some(&gitspace_domain::history::Change {
                    side: gitspace_domain::history::Side::Working,
                    code: 'M',
                    path: PathBuf::from("other.txt"),
                    previous: None,
                }),
            )?;
            assert!(
                quick_index(
                    &canon,
                    &git_dir,
                    true,
                    GitAction::Stage,
                    Some(&gitspace_domain::history::Change {
                        side: gitspace_domain::history::Side::Conflict,
                        code: 'U',
                        path: PathBuf::from("shared.txt"),
                        previous: None,
                    }),
                )
                .is_err()
            );
            assert!(quick_index(&canon, &git_dir, true, GitAction::UnstageAll, None).is_err());
            assert!(
                quick_index_paths(
                    &canon,
                    &git_dir,
                    true,
                    GitAction::Unstage,
                    &[PathBuf::from("shared.txt")],
                )
                .is_err()
            );
            assert!(
                quick_index_paths(
                    &canon,
                    &git_dir,
                    true,
                    GitAction::DiscardFile,
                    &[PathBuf::from("shared.txt")],
                )
                .is_err()
            );
            ok_git(&["reset", "-q", "HEAD", "--", "other.txt"])?;
            ok_git(&["checkout", "--", "other.txt"])?;
            let _ = control_operation(&canon, &git_dir, OperationAction::Abort, None)?;
            assert_eq!(ok_git(&["rev-parse", "HEAD"])?, main_oid);
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);

            let cp2 = run_git(&["cherry-pick", &topic_oid])?;
            assert!(!cp2.status.success());
            resolve_conflict(&canon, Path::new("shared.txt"), "theirs")?;
            let _ = control_operation(&canon, &git_dir, OperationAction::Continue, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);
            assert_ne!(ok_git(&["rev-parse", "HEAD"])?, main_oid);
            assert_eq!(
                std::fs::read_to_string(canon.join("shared.txt"))?,
                "topic-val\n"
            );

            // 3. 冲突 merge：Abort 与 resolve + Continue
            ok_git(&["reset", "--hard", &main_oid])?;
            let mg = run_git(&["merge", "topic"])?;
            assert!(!mg.status.success());
            assert_eq!(
                super::super::history::active_operation(&git_dir)?.as_deref(),
                Some("合并")
            );
            let _ = control_operation(&canon, &git_dir, OperationAction::Abort, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);
            let mg2 = run_git(&["merge", "topic"])?;
            assert!(!mg2.status.success());
            resolve_conflict(&canon, Path::new("shared.txt"), "ours")?;
            let _ = control_operation(&canon, &git_dir, OperationAction::Continue, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);

            // 4. 冲突 rebase：Skip 与 resolve + Continue
            ok_git(&["reset", "--hard", &main_oid])?;
            let rb = run_git(&["rebase", "topic"])?;
            assert!(!rb.status.success());
            assert_eq!(
                super::super::history::active_operation(&git_dir)?.as_deref(),
                Some("变基")
            );
            let _ = control_operation(&canon, &git_dir, OperationAction::Skip, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);
            ok_git(&["reset", "--hard", &main_oid])?;
            let rb2 = run_git(&["rebase", "topic"])?;
            assert!(!rb2.status.success());
            resolve_conflict(&canon, Path::new("shared.txt"), "theirs")?;
            let _ = control_operation(&canon, &git_dir, OperationAction::Continue, None)?;
            assert_eq!(super::super::history::active_operation(&git_dir)?, None);

            // 5. index.lock 拒绝自动删除
            std::fs::write(git_dir.join("index.lock"), "")?;
            let lock_err = control_operation(&canon, &git_dir, OperationAction::Abort, None);
            assert!(lock_err.is_err());
            assert!(git_dir.join("index.lock").exists());
            let _ = std::fs::remove_file(git_dir.join("index.lock"));

            // 6. 二分定位拒绝 Quit（与 operation_capabilities 一致）
            std::fs::write(git_dir.join("BISECT_START"), "main\n")?;
            let bisect_quit_err = control_operation(&canon, &git_dir, OperationAction::Quit, None);
            assert!(bisect_quit_err.is_err());
            let _ = std::fs::remove_file(git_dir.join("BISECT_START"));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn pull_rebases_diverged_branches_linearly_and_fast_forwards() -> io::Result<()> {
        let base = std::env::temp_dir().join(format!(
            "gitspace-rebase-pull-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let res = (|| -> io::Result<()> {
            std::fs::create_dir_all(&base)?;
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(&base)
                    .env("GIT_AUTHOR_NAME", "Tester")
                    .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                    .env("GIT_COMMITTER_NAME", "Tester")
                    .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args([
                        "-c",
                        "commit.gpgSign=false",
                        "-c",
                        "core.hooksPath=/dev/null",
                    ])
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(format!(
                        "git {args:?} failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    )));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };

            run_git(&["init", "-b", "main"])?;
            run_git(&["config", "user.name", "Tester"])?;
            run_git(&["config", "user.email", "tester@example.invalid"])?;
            run_git(&["config", "commit.gpgSign", "false"])?;
            std::fs::write(base.join("base.txt"), "base\n")?;
            run_git(&["add", "-A"])?;
            run_git(&["commit", "-m", "base"])?;
            let base_oid = run_git(&["rev-parse", "HEAD"])?;

            // 远端提交
            run_git(&["checkout", "-b", "upstream"])?;
            std::fs::write(base.join("remote.txt"), "remote\n")?;
            run_git(&["add", "remote.txt"])?;
            run_git(&["commit", "-m", "remote commit"])?;
            let c_remote = run_git(&["rev-parse", "HEAD"])?;
            let c_remote_oid =
                Oid::parse(&c_remote).ok_or_else(|| io::Error::other("bad remote oid"))?;

            // 1. 快进场景：本地纯落后远端时 Rebase 直接快进到 c_remote
            run_git(&["checkout", "main"])?;
            run_git(&["reset", "--hard", &base_oid])?;
            let canon = base.canonicalize()?;
            integrate_fetched_oid(&canon, &c_remote, PullStrategy::Rebase, None)?;
            assert_eq!(run_git(&["rev-parse", "HEAD"])?, c_remote);

            // 2. 分叉场景：本地提交变基到远端提交之上，生成线性历史（单父提交）
            run_git(&["reset", "--hard", &base_oid])?;
            std::fs::write(base.join("local.txt"), "local\n")?;
            run_git(&["add", "local.txt"])?;
            run_git(&["commit", "-m", "local commit"])?;
            let c_local_before = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad local oid"))?;

            integrate_fetched_oid(&canon, &c_remote, PullStrategy::Rebase, None)?;
            let new_head = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad new head"))?;
            let parents = run_git(&["rev-list", "--parents", "-n", "1", "HEAD"])?;
            assert_eq!(
                parents.split_whitespace().count(),
                2,
                "expected linear single-parent commit after rebase, got: {parents}"
            );
            assert!(super::super::history::ancestor(
                &canon,
                &c_remote_oid,
                &new_head
            )?);
            assert!(!super::super::history::ancestor(
                &canon,
                &c_local_before,
                &new_head
            )?);

            // 3. autostash=true 时允许带未提交修改执行变基并在结束后保留修改内容
            std::fs::write(base.join("base.txt"), "dirty-autostash\n")?;
            let before_autostash = run_git(&["rev-parse", "HEAD"])?;
            integrate_fetched_oid_with_autostash(
                &canon,
                &c_remote,
                PullStrategy::Rebase,
                None,
                true,
            )?;
            assert_eq!(run_git(&["rev-parse", "HEAD"])?, before_autostash);
            assert_eq!(
                std::fs::read_to_string(base.join("base.txt"))?,
                "dirty-autostash\n"
            );
            assert_eq!(
                std::fs::read_to_string(canon.join("remote.txt"))?,
                "remote\n"
            );
            assert_eq!(std::fs::read_to_string(canon.join("local.txt"))?, "local\n");
            assert_eq!(
                super::super::history::active_operation(&canon.join(".git"))?,
                None
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn resolve_conflict_handles_delete_modify_sides() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-conflict-dm-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<bool> {
                let st = std::process::Command::new("git")
                    .current_dir(&base)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "Tester")
                    .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                    .env("GIT_COMMITTER_NAME", "Tester")
                    .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                    .status()?;
                Ok(st.success())
            };
            assert!(run_git(&["init", "-b", "main"])?);
            std::fs::write(base.join("a.txt"), "base\n")?;
            std::fs::write(base.join("b.txt"), "base\n")?;
            assert!(run_git(&["add", "."])?);
            assert!(run_git(&["commit", "-m", "base"])?);

            assert!(run_git(&["checkout", "-b", "theirs"])?);
            std::fs::write(base.join("a.txt"), "modified-by-theirs\n")?;
            assert!(run_git(&["rm", "b.txt"])?);
            assert!(run_git(&["add", "a.txt"])?);
            assert!(run_git(&["commit", "-m", "theirs"])?);

            assert!(run_git(&["checkout", "main"])?);
            assert!(run_git(&["rm", "a.txt"])?);
            std::fs::write(base.join("b.txt"), "modified-by-ours\n")?;
            assert!(run_git(&["add", "b.txt"])?);
            assert!(run_git(&["commit", "-m", "ours"])?);

            // 合并应产生两处删除/修改冲突
            assert!(!run_git(&["merge", "--no-edit", "theirs"])?);
            let canon = base.canonicalize()?;
            // a.txt: ours 已删 → 选 ours 应执行 git rm -f 并移除文件
            resolve_conflict(&canon, Path::new("a.txt"), "ours")?;
            assert!(!canon.join("a.txt").exists());
            // b.txt: theirs 已删 → 选 ours 应保留并暂存
            resolve_conflict(&canon, Path::new("b.txt"), "ours")?;
            assert_eq!(
                std::fs::read_to_string(canon.join("b.txt"))?,
                "modified-by-ours\n"
            );
            let st = super::super::history::read_status(&canon, &canon.join(".git"))?;
            assert!(
                !st.changes
                    .iter()
                    .any(|c| c.side == gitspace_domain::history::Side::Conflict)
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn todo_plan_allows_reword_and_commit_msg_editor_guards_path() -> io::Result<()> {
        let a = Oid::parse(&"1".repeat(40)).ok_or_else(|| action_err("oid a"))?;
        let b = Oid::parse(&"2".repeat(40)).ok_or_else(|| action_err("oid b"))?;
        let raw = format!("pick {} first\npick {} second\n", a.short(), b.short());
        let parsed = parse_rebase_plan(
            &format!("reword:{},squash:{}", a.as_str(), b.as_str()),
            &[a.clone(), b.clone()],
        )?;
        let rewritten = todo_plan(&raw, &parsed)?;
        assert_eq!(
            rewritten,
            format!("reword {}\nsquash {}\n", a.as_str(), b.as_str())
        );

        // 非合法 COMMIT_EDITMSG 路径必须被拒绝
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("gitspace-msg-guard-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let bogus = dir.join("not-editmsg.txt");
        std::fs::write(&bogus, "old\n")?;
        let guard_res = commit_msg_editor(&bogus);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(guard_res.is_err());

        // 验证无依赖消息编解码与中文多行保真
        let mut msgs = BTreeMap::new();
        msgs.insert(a.clone(), "feat: 新说明\n正文行".to_owned());
        let encoded = encode_commit_msgs(&msgs);
        let decoded = decode_commit_msgs(&encoded)?;
        assert_eq!(decoded, vec![(a, "feat: 新说明\n正文行".to_owned())]);
        Ok(())
    }

    #[test]
    fn select_rebase_commit_msg_finds_squash_msg_before_trailing_fixup() -> io::Result<()> {
        let a = Oid::parse(&"1".repeat(40)).ok_or_else(|| action_err("oid a"))?;
        let b = Oid::parse(&"2".repeat(40)).ok_or_else(|| action_err("oid b"))?;
        let c = Oid::parse(&"3".repeat(40)).ok_or_else(|| action_err("oid c"))?;
        let done = format!(
            "pick {} base\nsquash {} mid\nfixup {} tip\n",
            a.short(),
            b.short(),
            c.short()
        );
        let msgs = vec![
            (a.clone(), "should not override squash group".to_owned()),
            (b, "feat: combined B message".to_owned()),
        ];
        assert_eq!(
            select_rebase_commit_msg(&done, &msgs)?,
            Some("feat: combined B message".to_owned())
        );
        // 若 squash/fixup 组内无自定义说明，继续检查组首基提交的自定义说明（防止覆盖丢失 reword 说明）。
        let only_head = vec![(a.clone(), "head custom".to_owned())];
        assert_eq!(
            select_rebase_commit_msg(&done, &only_head)?,
            Some("head custom".to_owned())
        );
        // 若组首及全部 squash/fixup 均无自定义说明，返回 None 保留 Git 合并说明。
        let unrelated = Oid::parse(&"9".repeat(40)).ok_or_else(|| action_err("oid 9"))?;
        assert_eq!(
            select_rebase_commit_msg(&done, &[(unrelated, "other".to_owned())])?,
            None
        );
        // 单独 reword 仍能正常命中。
        let reword_done = format!("reword {} head\n", "1".repeat(10));
        assert_eq!(
            select_rebase_commit_msg(&reword_done, &only_head)?,
            Some("head custom".to_owned())
        );
        // 校验变基侧车文件在 orig-head 匹配与不匹配时的行为。
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_dir =
            std::env::temp_dir().join(format!("gitspace-sidecar-{}-{nanos}", std::process::id()));
        let git_dir = tmp_dir.join("git");
        let rm_dir = git_dir.join("rebase-merge");
        std::fs::create_dir_all(&rm_dir)?;
        let sidecar_check = (|| -> io::Result<()> {
            let encoded =
                encode_commit_msgs(&BTreeMap::from([(a.clone(), "sidecar msg".to_owned())]));
            save_rebase_msgs_sidecar(&git_dir, a.as_str(), &encoded)?;
            std::fs::write(rm_dir.join("orig-head"), format!("{}\n", a.as_str()))?;
            assert_eq!(load_rebase_msgs_sidecar(&git_dir)?, Some(encoded));
            std::fs::write(rm_dir.join("orig-head"), format!("{}\n", "9".repeat(40)))?;
            assert_eq!(load_rebase_msgs_sidecar(&git_dir)?, None);
            clear_rebase_msgs_sidecar(&git_dir);
            assert!(!git_dir.join(REBASE_MSGS_FILE).exists());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&tmp_dir);
        sidecar_check?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn round2_guards_reject_trailing_slash_symlink_and_non_conflict_delete() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gitspace-r2-git-{}-{nanos}", std::process::id()));
        let outside =
            std::env::temp_dir().join(format!("gitspace-r2-out-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(&outside)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<bool> {
                let st = std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .status()?;
                Ok(st.success())
            };
            assert!(run_git(&["init", "-b", "main"])?);
            std::fs::write(root.join("tracked.txt"), "hello\n")?;
            assert!(run_git(&["add", "tracked.txt"])?);
            assert!(run_git(&["commit", "-m", "init"])?);
            let canon = root.canonicalize()?;
            let git_dir = canon.join(".git");
            let co = gitspace_domain::CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: gitspace_domain::WorkspaceKey::fresh(),
                    common: gitspace_domain::DirectoryIdentity {
                        path: git_dir,
                        inode: 0,
                        created: None,
                    },
                },
                git_dir: canon.join(".git"),
                relative_path: PathBuf::from("."),
            };
            let hist = super::super::history::read(&canon, &co, None, 16)?;

            // 未冲突的普通已跟踪文件不得通过 resolve_conflict("delete") 被强删，is_unmerged_path 须为 false。
            assert!(!super::super::review::is_unmerged_path(
                &canon,
                Path::new("tracked.txt")
            )?);
            assert!(resolve_conflict(&canon, Path::new("tracked.txt"), "delete").is_err());
            assert!(canon.join("tracked.txt").is_file());

            // 带尾部 `/` 的符号链接不得逃逸仓库根目录创建工作树。
            std::os::unix::fs::symlink(&outside, canon.join("evil_link"))?;
            let intent = Intent {
                action: GitAction::WorktreeAdd,
                parameter: "evil_link/|feat/escape".into(),
                commit: None,
            };
            assert!(execute(&canon, &hist, &intent, None, &[]).is_err());
            let intent_dot = Intent {
                action: GitAction::WorktreeAdd,
                parameter: "evil_link/.|feat/escape2".into(),
                commit: None,
            };
            assert!(execute(&canon, &hist, &intent_dot, None, &[]).is_err());
            assert!(!outside.join(".git").exists());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
        res
    }
}
