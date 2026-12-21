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
    path::{Path, PathBuf},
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
/// 仅接受完整排列或受限 `op:oid,...` 变基计划（禁止 `exec` 与遗漏/重复）。
pub fn parse_rebase_plan(input: &str, ids: &[Oid]) -> io::Result<Vec<(String, Oid)>> {
    let trimmed = input.trim();
    if trimmed.contains(':') {
        let mut plan = vec![];
        let mut seen = std::collections::BTreeSet::new();
        for token in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (op, raw_id) = token.split_once(':').ok_or_else(denied)?;
            if !matches!(op, "pick" | "squash" | "fixup" | "drop") {
                return Err(denied());
            }
            let oid = Oid::parse(raw_id).ok_or_else(denied)?;
            if !ids.contains(&oid) || !seen.insert(oid.clone()) {
                return Err(denied());
            }
            plan.push((op.to_owned(), oid));
        }
        if plan.len() != ids.len() || !(1..=32).contains(&plan.len()) {
            return Err(denied());
        }
        let first_kept = plan.iter().find(|(op, _)| op != "drop");
        if first_kept.is_none()
            || matches!(first_kept.map(|(op, _)| op.as_str()), Some("squash" | "fixup"))
        {
            return Err(io::Error::other("变基计划至少保留一笔且首笔不能是合并/压缩"));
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
    Ok(order.into_iter().map(|id| ("pick".to_owned(), id)).collect())
}

/// 仅对 Git 生成的原 pick 行按批准计划改写（仅允许 pick/squash/fixup/drop）。
fn todo_plan(raw: &str, plan: &[(String, Oid)]) -> io::Result<String> {
    let mut seen = std::collections::BTreeSet::new();
    let expected: Vec<&Oid> = plan.iter().map(|(_, id)| id).collect();
    for line in raw.lines().filter(|s| !s.is_empty() && !s.starts_with('#')) {
        let mut parts = line.split_whitespace();
        if parts.next() != Some("pick") {
            return Err(denied());
        }
        let prefix = parts.next().filter(|s| s.len() >= 7).ok_or_else(denied)?;
        let mut matches = expected
            .iter()
            .copied()
            .filter(|id| id.as_str().starts_with(prefix));
        let id = matches.next().ok_or_else(denied)?;
        if matches.next().is_some() || !seen.insert(id) {
            return Err(denied());
        }
    }
    if seen.len() != plan.len() || !(1..=32).contains(&seen.len()) {
        return Err(denied());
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
fn resolve_git_dir(root: &Path) -> io::Result<PathBuf> {
    let dot = root.join(".git");
    let meta = dot.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        return Err(denied());
    }
    if meta.is_dir() {
        return dot.canonicalize();
    }
    if !meta.is_file() || meta.len() > 4096 {
        return Err(denied());
    }
    let raw = std::fs::read_to_string(&dot)?;
    let first = raw.lines().next().unwrap_or("").trim_end_matches('\r');
    let target = first.strip_prefix("gitdir:").map(str::trim).unwrap_or("");
    if target.is_empty() || target.chars().any(char::is_control) {
        return Err(denied());
    }
    let candidate = Path::new(target);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let canonical = resolved.canonicalize()?;
    if !canonical.is_dir() {
        return Err(denied());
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
        return Err(denied());
    }
    let plan = std::env::var("GITSPACE_SEQUENCE")
        .map_err(|_| denied())?
        .split(',')
        .map(|s| {
            let (op, raw) = s.split_once(':').unwrap_or(("pick", s));
            if !matches!(op, "pick" | "squash" | "fixup" | "drop") {
                return Err(denied());
            }
            Ok((op.to_owned(), Oid::parse(raw).ok_or_else(denied)?))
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
        return Err(denied());
    }
    let mut text = String::new();
    f.read_to_string(&mut text)?;
    let checked = todo_plan(&text, &plan)?;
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
    let dot_git = root.join(".git");
    let valid_checkout =
        dot_git == h.checkout.git_dir || (dot_git.is_file() && h.checkout.git_dir.is_dir());
    if !blockers(h, i).is_empty() || !valid_checkout {
        return Err(denied());
    }
    let name = i.parameter.as_str();
    let selected = || i.commit.as_ref().map(Oid::as_str).ok_or_else(denied);
    let mut cmd = checked_command(root, matches!(i.action, Merge | Pick | Revert | Rebase))?;
    let args = match i.action {
        // 暂存必须通过索引锁下的候选发布入口执行。
        Stage | Unstage => return Err(denied()),
        StageAll => vec!["add", "-A"],
        UnstageAll => {
            if h.oid.is_some() {
                vec!["reset", "-q", "HEAD", "--"]
            } else {
                vec!["rm", "-r", "--cached", "--", "."]
            }
        }
        DiscardFile => {
            let rel = Path::new(name);
            if !gitspace_domain::history::work_path(rel) {
                return Err(denied());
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
                    return Err(denied());
                }
                let root_canon = root.canonicalize()?;
                let target = root.join(rel);
                if let Some(parent) = target.parent() {
                    let parent_canon = parent.canonicalize()?;
                    if !parent_canon.starts_with(&root_canon) {
                        return Err(denied());
                    }
                }
                let meta = std::fs::symlink_metadata(&target)?;
                if meta.file_type().is_symlink() || meta.file_type().is_file() {
                    std::fs::remove_file(&target)?;
                } else if meta.file_type().is_dir() {
                    std::fs::remove_dir_all(&target)?;
                } else {
                    return Err(denied());
                }
                return Ok(());
            }
        }
        CommitIndex => return super::delivery::commit_index(root, name),
        AmendCommit => return super::delivery::amend_commit(root, name),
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
        WorktreeAdd => {
            let (rel, branch) = name.split_once('|').ok_or_else(denied)?;
            let target = root.join(rel.trim());
            let mut wt_cmd = checked_command(root, false)?;
            return perform(wt_cmd.args([
                "worktree",
                "add",
                "-b",
                branch.trim(),
                "--",
                target.to_str().ok_or_else(denied)?,
            ]));
        }
        WorktreeRemove => {
            let mut wt_cmd = checked_command(root, false)?;
            return perform(wt_cmd.args(["worktree", "remove", "--", name.trim()]));
        }
        WorktreePrune => vec!["worktree", "prune"],
        Rebase => {
            let sequence = if i.parameter.trim().contains(':') {
                i.parameter.trim().to_owned()
            } else {
                if !(2..=32).contains(&order.len()) {
                    return Err(denied());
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
    let rel = path.to_str().ok_or_else(denied)?;
    match mode {
        "ours" | "theirs" => {
            let flag = if mode == "ours" { "--ours" } else { "--theirs" };
            perform(checked_command(root, false)?.args(["checkout", flag, "--", rel]))?;
            perform(checked_command(root, false)?.args(["add", "--", rel]))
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
                return Err(io::Error::other("文件仍包含未清理的冲突标记，禁止标记已解决"));
            }
            perform(checked_command(root, false)?.args(["add", "--", rel]))
        }
        _ => Err(denied()),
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
    let mut cmd = checked_command(root, false)?;
    match action {
        Stage => {
            let c = change.ok_or_else(denied)?;
            if !gitspace_domain::history::work_path(&c.path)
                || c.previous
                    .as_ref()
                    .is_some_and(|p| !gitspace_domain::history::work_path(p))
            {
                return Err(denied());
            }
            cmd.args(["add", "--all", "--"])
                .args(c.previous.iter())
                .arg(&c.path);
        }
        Unstage => {
            let c = change.ok_or_else(denied)?;
            if !gitspace_domain::history::work_path(&c.path)
                || c.previous
                    .as_ref()
                    .is_some_and(|p| !gitspace_domain::history::work_path(p))
            {
                return Err(denied());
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
                cmd.args(["rm", "-r", "--cached", "--", "."]);
            }
        }
        _ => return Err(denied()),
    }
    perform(&mut cmd)?;
    super::history::read_status_after_filter_check(root, git_dir, None)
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
            assert_eq!(resolve_git_dir(&primary)?, primary.join(".git").canonicalize()?);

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
}
