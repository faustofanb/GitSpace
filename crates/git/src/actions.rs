//! 人工单仓动作。只接受已验证的固定动作参数，无自由命令入口。
use super::{
    delivery::checked_command,
    query,
    trees::{self, safe_command},
};
use gitspace_domain::{
    Head,
    history::{GitAction, History, Intent, Oid, blockers},
    policy::branch_name,
};
use std::{
    io::{self, Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
};

/// 不把仓配置、远端或钩子输出回显到日志。
fn denied() -> io::Error {
    io::Error::other("目标、权限或批准的 Git 参数失效")
}

/// 校验远端读写地址唯一且相同，不接受额外的接收程序、镜像或注入的推送选项。
pub fn endpoint(root: &Path, remote: &str, push: bool) -> io::Result<String> {
    let endpoint = trees::endpoint(root, remote)?;
    if push {
        let value = query(root, &["remote", "get-url", "--push", "--all", remote])?;
        let options = query(
            root,
            &[
                "config",
                "--includes",
                "--name-only",
                "--get-regexp",
                r"^(remote\..*\.(receivepack|pushurl|mirror)|push\.(pushoption|recursesubmodules|gpgsign))$",
            ],
        )?;
        if !value.status.success()
            || super::output_line(&value.stdout)? != endpoint
            || options.status.code() != Some(1)
        {
            return Err(denied());
        }
    }
    Ok(endpoint)
}
/// 限定当前分支与唯一跟踪引用，不隐式拉取同名以外的分支。
pub fn remote_branch(h: &History, i: &Intent) -> io::Result<String> {
    let Head::Branch(current) = &h.head else {
        return Err(denied());
    };
    let branch = if matches!(i.action, GitAction::Fetch | GitAction::Pull) {
        let upstream = h
            .status
            .upstream
            .as_deref()
            .and_then(|s| s.strip_prefix(&format!("{}/", i.parameter)));
        if i.action == GitAction::Pull {
            upstream.ok_or_else(denied)?
        } else {
            upstream.unwrap_or(current)
        }
    } else {
        current
    };
    if !branch_name(branch) {
        return Err(denied());
    }
    Ok(branch.into())
}
/// 获取使用既有 HTTPS 白名单。推送只发批准的完整对象到本地当前分支的同名目标。
fn transmit(root: &Path, h: &History, i: &Intent, address: &str) -> io::Result<()> {
    let remote = i.parameter.as_str();
    let push = i.action == GitAction::Push;
    if endpoint(root, remote, push)? != address {
        return Err(denied());
    }
    let branch = remote_branch(h, i)?;
    if !push {
        let oid = trees::fetch(root, remote, &branch, address)?;
        if i.action == GitAction::Fetch {
            return Ok(());
        }
        if !h
            .refs
            .iter()
            .any(|r| r.name == format!("refs/remotes/{remote}/{branch}") && r.oid == oid)
        {
            return Err(io::Error::other(
                "跟踪引用已更新，未快进本地分支。请核对新提交再确认",
            ));
        }
        let now = super::inspect(root)?;
        if now.head != h.head
            || now.oid.as_deref() != h.oid.as_ref().map(Oid::as_str)
            || super::history::read_status(root, &h.checkout.git_dir)? != h.status
        {
            return Err(denied());
        }
        return perform(checked_command(root, true)?.args([
            "merge",
            "--ff-only",
            "--no-overwrite-ignore",
            "--no-edit",
            oid.as_str(),
        ]));
    }
    let oid = h.oid.as_ref().ok_or_else(denied)?.as_str();
    let target = format!("refs/heads/{branch}");
    let args = [
        "-c",
        "credential.helper=",
        "-c",
        "http.followRedirects=false",
        "-c",
        "http.lowSpeedLimit=1",
        "-c",
        "http.lowSpeedTime=30",
    ];
    let mut cmd = checked_command(root, true)?;
    cmd.env("GIT_ALLOW_PROTOCOL", "https").args(args).args([
        "push",
        "--no-force",
        "--no-follow-tags",
        "--recurse-submodules=no",
        "--",
        remote,
        &format!("{oid}:{target}"),
    ]);
    perform(&mut cmd)?;
    let check = safe_command(root, &args)?
        .env("GIT_ALLOW_PROTOCOL", "https")
        .args(["ls-remote", "--exit-code", "--heads", "--", remote, &target])
        .output()?;
    if !check.status.success() || super::output_line(&check.stdout)? != format!("{oid}\t{target}") {
        return Err(io::Error::other("远端结果待核，请勿直接重推"));
    }
    Ok(())
}
/// 只接受完整排列，禁止通过指令、消息或省略变相执行脚本和删除提交。
pub fn permutation(input: &str, ids: &[Oid]) -> io::Result<Vec<Oid>> {
    if !(2..=32).contains(&ids.len()) {
        return Err(denied());
    }
    let mut order = vec![];
    for token in input.split_whitespace() {
        let id = token
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| ids.get(i))
            .ok_or_else(denied)?;
        if order.contains(id) {
            return Err(denied());
        }
        order.push(id.clone());
    }
    if order.len() != ids.len() || order == ids {
        return Err(denied());
    }
    Ok(order)
}
/// 仅对 Git 生成的原 pick 行换序，不保留任何可执行扩展行。
fn todo(raw: &str, order: &[Oid]) -> io::Result<String> {
    let mut seen = std::collections::BTreeSet::new();
    for line in raw.lines().filter(|s| !s.is_empty() && !s.starts_with('#')) {
        let mut parts = line.split_whitespace();
        if parts.next() != Some("pick") {
            return Err(denied());
        }
        let prefix = parts.next().filter(|s| s.len() >= 7).ok_or_else(denied)?;
        let mut matches = order.iter().filter(|id| id.as_str().starts_with(prefix));
        let id = matches.next().ok_or_else(denied)?;
        if matches.next().is_some() || !seen.insert(id) {
            return Err(denied());
        }
    }
    if seen.len() != order.len() || !(2..=32).contains(&seen.len()) {
        return Err(denied());
    }
    Ok(order
        .iter()
        .map(|id| format!("pick {}\n", id.as_str()))
        .collect())
}
/// 仅 Git 调起。原地打开本次变基的独占清单，拒绝重定向和硬链接。
pub fn sequence_editor(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let root = std::env::current_dir()?;
    let allowed = root.join(".git/rebase-merge/git-rebase-todo");
    if path.canonicalize()? != allowed
        || !allowed.symlink_metadata()?.is_file()
        || !root.join(".git/rebase-merge/orig-head").is_file()
    {
        return Err(denied());
    }
    let order = std::env::var("GITSPACE_SEQUENCE")
        .map_err(|_| denied())?
        .split(',')
        .map(|s| Oid::parse(s).ok_or_else(denied))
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
        return Err(denied());
    }
    let mut text = String::new();
    f.read_to_string(&mut text)?;
    let checked = todo(&text, &order)?;
    f.rewind()?;
    f.write_all(checked.as_bytes())?;
    f.set_len(checked.len() as u64)?;
    f.sync_all()
}
/// 仅根据成功退出与后续实况判定结果。失败不重置、不自动重放。
fn perform(cmd: &mut Command) -> io::Result<()> {
    if !cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        return Err(io::Error::other(
            "Git 未完成，请核对本地身份、钩子、冲突与实际引用。不会自动回滚或重试",
        ));
    }
    Ok(())
}
/// 分派从预览得到的单一意图。受管需求树只允许原工作流写入。
pub fn execute(
    root: &Path,
    h: &History,
    i: &Intent,
    address: Option<&str>,
    order: &[Oid],
) -> io::Result<()> {
    use GitAction::*;
    if !blockers(h, i).is_empty()
        || h.checkout.git_dir != h.checkout.repo.common.path
        || root.join(".git") != h.checkout.git_dir
    {
        return Err(denied());
    }
    let name = i.parameter.as_str();
    let selected = || i.commit.as_ref().map(Oid::as_str).ok_or_else(denied);
    let mut cmd = checked_command(root, matches!(i.action, Merge | Pick | Revert | Rebase))?;
    let args = match i.action {
        Fetch | Push | Pull => return transmit(root, h, i, address.ok_or_else(denied)?),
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
        Revert => vec!["revert", "--no-edit", selected()?],
        SaveStash => vec!["stash", "push", "--keep-index"],
        ApplyStash => vec!["stash", "apply", name],
        PopStash => vec!["stash", "pop", name],
        DropStash => vec!["stash", "drop", name],
        Rebase => {
            if !(2..=32).contains(&order.len()) {
                return Err(denied());
            }
            cmd.env(
                "GIT_SEQUENCE_EDITOR",
                r#""$GITSPACE_EXECUTABLE" --gitspace-sequence"#,
            )
            .env("GITSPACE_EXECUTABLE", std::env::current_exe()?)
            .env(
                "GITSPACE_SEQUENCE",
                order.iter().map(Oid::as_str).collect::<Vec<_>>().join(","),
            );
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

#[cfg(test)]
mod tests {
    use super::*;
    /// 拒绝重复、遗漏、命令注入和不完整的交互式清单。
    #[test]
    fn sequence_is_only_a_permutation() -> io::Result<()> {
        let ids = ["a", "b"]
            .map(|c| Oid::parse(&c.repeat(40)).ok_or_else(denied))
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
}
