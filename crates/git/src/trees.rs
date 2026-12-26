//! 已获准的单步 Git 适配器。所有路径来自工作区边界检查，所有版本都使用完整对象号。

use super::{
    command,
    history::{ancestor, check_filters, read_status},
    inspect_checkout, parse_path, query,
};
use gitspace_domain::{
    Head,
    history::{Oid, work_path},
    policy::{Method, branch_name},
};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
};

/// 链接检出的真实管理目录及 common dir。调用者还要核对文件系统身份和原始登记。
pub fn linked(root: &Path, branch: &str) -> io::Result<(PathBuf, PathBuf, Oid)> {
    let state = inspect_checkout(root, false)?;
    if state.head != Head::Branch(branch.into()) {
        return Err(io::Error::other("注册分支与受管绑定不符"));
    }
    let path = query(root, &["rev-parse", "--absolute-git-dir"])?;
    if !path.status.success() {
        return Err(io::Error::other("无法核实工作树管理目录"));
    }
    let git = parse_path(
        path.stdout
            .strip_suffix(b"\n")
            .ok_or_else(|| io::Error::other("管理路径缺失"))?,
    )?;
    let oid = state
        .oid
        .as_deref()
        .and_then(Oid::parse)
        .ok_or_else(|| io::Error::other("工作树提交不可读"))?;
    Ok((git, state.common_dir, oid))
}

/// 非交互执行（受本地写超时与进程组回收保护），失败时附带脱敏且完整的错误输出。
fn perform(cmd: Command) -> io::Result<()> {
    let out = super::run_child_captured(
        cmd,
        "worktree",
        16 * 1024 * 1024,
        super::LOCAL_WRITE_TIMEOUT,
        None,
        None,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(super::format_git_failure(
            "Git 工作树操作",
            out.status,
            &out.stderr,
            &out.stdout,
        )));
    }
    Ok(())
}

/// 写文件前再次排除用户配置的外部过滤器、合并驱动、自动签名与维护程序。
pub(crate) fn safe_command(root: &Path, args: &[&str]) -> io::Result<Command> {
    check_filters(root)?;
    let flags = query(
        root,
        &[
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^merge\..*\.driver$|^core\.(alternaterefscommand|sshcommand)$",
        ],
    )?;
    if flags.status.code() != Some(1) {
        return Err(io::Error::other("仓配置可能启动外部程序，暂停执行"));
    }
    let mut cmd = command(
        root,
        &[
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "submodule.recurse=false",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "rerere.enabled=false",
            "-c",
            "merge.autoStash=false",
            "-c",
            "core.editor=false",
        ],
    );
    cmd.args(args);
    Ok(cmd)
}

/// 在 Git 最后一层拒绝已有路径，创建时禁用自动跟踪与远端猜测。
pub fn mount(root: &Path, path: &Path, branch: &str, base: &Oid, new: bool) -> io::Result<()> {
    if !path.is_absolute()
        || !branch_name(branch)
        || !matches!(path.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
    {
        return Err(io::Error::other("建树目录已存在或分支名无效"));
    }
    let mut cmd = safe_command(root, &["worktree", "add", "--no-guess-remote"])?;
    if new {
        cmd.args(["--no-track", "-b", branch]);
    } else if resolve(root, branch)? != *base {
        return Err(io::Error::other("模板分支已移动"));
    }
    cmd.arg("--")
        .arg(path)
        .arg(if new { base.as_str() } else { branch });
    perform(cmd)
}

/// 只解析已验证的完整分支引用，不解释用户修订表达式。
pub fn resolve(root: &Path, branch: &str) -> io::Result<Oid> {
    if !branch_name(branch) {
        return Err(io::Error::other("分支名无效"));
    }
    let output = query(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )?;
    if !output.status.success() {
        return Err(io::Error::other("未找到目标分支"));
    }
    Oid::parse(super::output_line(&output.stdout)?)
        .ok_or_else(|| io::Error::other("目标提交不可读"))
}

/// 仅引用模板不可写入已经检出的分支。比较旧值的原子更新只允许快进。
pub fn advance(root: &Path, branch: &str, old: &Oid, new: &Oid) -> io::Result<()> {
    let h = super::inspect(root)?;
    let used = |head: &Head| matches!(head,Head::Branch(name) if name==branch);
    if used(&h.head)
        || h.occupied.iter().any(|t| t.head.as_ref().is_some_and(used))
        || resolve(root, branch)? != *old
        || !ancestor(root, old, new)?
    {
        return Err(io::Error::other("分支已挂载、已移动或无法安全快进"));
    }
    perform(safe_command(
        root,
        &[
            "update-ref",
            "--no-deref",
            &format!("refs/heads/{branch}"),
            new.as_str(),
            old.as_str(),
        ],
    )?)
}

/// 唯有受管固定模板或用户指定的主目录能在本地合流。禁止自动暂存及丢弃用户改动。
pub fn synchronize(
    root: &Path,
    git: &Path,
    branch: &str,
    old: &Oid,
    new: &Oid,
    method: Method,
) -> io::Result<()> {
    let state = read_status(root, git)?;
    if !state.changes.is_empty()
        || state.operation.is_some()
        || super::read_head(root)? != Head::Branch(branch.into())
        || resolve(root, branch)? != *old
    {
        return Err(io::Error::other(
            "模板状态不再符合预览，请核对本地修改和分支",
        ));
    }
    let cmd = match method {
        Method::FastForward => safe_command(
            root,
            &[
                "merge",
                "--ff-only",
                "--no-autostash",
                "--no-overwrite-ignore",
                new.as_str(),
            ],
        )?,
        Method::Merge => safe_command(
            root,
            &[
                "merge",
                "--ff",
                "--no-edit",
                "--no-autostash",
                "--no-overwrite-ignore",
                new.as_str(),
            ],
        )?,
        Method::Rebase => return Err(io::Error::other("改写模板历史须独立授权")),
    };
    perform(cmd)?;
    let end = resolve(root, branch)?;
    if !ancestor(root, new, &end)? || !ancestor(root, old, &end)? {
        return Err(io::Error::other("合流后的祖先关系不符，请核对现场"));
    }
    Ok(())
}

/// 白名单只允许被 Git 忽略的未跟踪文件，索引含同路径时一律拒绝。
pub fn ignored(root: &Path, path: &Path) -> io::Result<()> {
    if !work_path(path) || path.as_os_str().as_encoded_bytes().starts_with(b":") {
        return Err(io::Error::other("文件不在仓内或路径含非法前缀"));
    }
    let mut cmd = command(root, &["check-ignore", "--quiet", "--"]);
    cmd.arg(path);
    let output = crate::strip_literal_pathspecs(&cmd).output()?;
    if !output.status.success() {
        return Err(io::Error::other("白名单文件已跟踪、未被忽略或无法确认"));
    }
    Ok(())
}

/// 仅接受已登记的无凭据 HTTPS 地址。原值只供端点指纹与执行前比较，不得写入审计。
pub fn endpoint(root: &Path, remote: &str) -> io::Result<String> {
    if !branch_name(remote)
        || remote.contains('/')
        || !super::inspect(root)?.remotes.iter().any(|r| r == remote)
    {
        return Err(io::Error::other("远端名未登记或有歧义"));
    }
    let result = query(root, &["remote", "get-url", "--all", remote])?;
    let value = super::output_line(&result.stdout)?;
    if !result.status.success()
        || !value.starts_with("https://")
        || value.contains(['@', '?', '#', '\\'])
        || value.chars().any(char::is_whitespace)
        || value.chars().any(char::is_control)
    {
        return Err(io::Error::other(
            "当前仅支持单一无凭据 HTTPS 跟踪地址，可选择仅提醒或本地基线",
        ));
    }
    // 不接受可改变端点、注入认证或委托外部命令的局部配置。
    let flags = query(
        root,
        &[
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^(url\.|http\.|credential\.|protocol\.|remote\..*\.(uploadpack|proxy|vcs|mirror)$)",
        ],
    )?;
    if flags.status.code() != Some(1) {
        return Err(io::Error::other("存在额外传输配置，禁止自动获取"));
    }
    Ok(value.to_owned())
}

/// 获取只更新指定跟踪引用。禁止强制更新、修剪、附带标签、递归和隐式认证。
pub fn fetch(root: &Path, remote: &str, branch: &str, expected: &str) -> io::Result<Oid> {
    if !branch_name(branch) || endpoint(root, remote)? != expected {
        return Err(io::Error::other("跟踪地址或分支已变化"));
    }
    let target = format!("refs/remotes/{remote}/{branch}");
    let refspec = format!("refs/heads/{branch}:{target}");
    let mut cmd = safe_command(
        root,
        &[
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=30",
            "fetch",
            "--no-tags",
            "--no-prune",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--refmap=",
            "--",
            remote,
            &refspec,
        ],
    )?;
    cmd.env("GIT_ALLOW_PROTOCOL", "https");
    perform(cmd)?;
    let result = query(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{target}^{{commit}}"),
        ],
    )?;
    if !result.status.success() {
        return Err(io::Error::other("未取得跟踪引用"));
    }
    Oid::parse(super::output_line(&result.stdout)?)
        .ok_or_else(|| io::Error::other("无法回读跟踪引用"))
}

/// 只读比较 `<base_ref>...HEAD`，返回 `(ahead, behind)`（不触发任何可选索引锁或钩子）。
pub fn rev_list_counts(root: &Path, base_ref: &str) -> io::Result<(usize, usize)> {
    let trimmed = base_ref.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "基准引用无效"));
    }
    let range = format!("{trimmed}...HEAD");
    let out = query(root, &["rev-list", "--left-right", "--count", &range, "--"])?;
    if !out.status.success() {
        return Err(io::Error::other("无法计算相对基准的提交差"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let behind = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| io::Error::other("rev-list 落后数格式无效"))?;
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| io::Error::other("rev-list 领先数格式无效"))?;
    Ok((ahead, behind))
}

/// 只读计算两个引用或提交对象的共同祖先提交号（`merge-base`）。
pub fn merge_base(root: &Path, a: &str, b: &str) -> io::Result<Oid> {
    let left = a.trim();
    let right = b.trim();
    if left.is_empty() || right.is_empty() || left.starts_with('-') || right.starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "merge-base 引用参数无效",
        ));
    }
    let out = query(root, &["merge-base", "--", left, right])?;
    if !out.status.success() {
        return Err(io::Error::other("无法解析共同祖先提交"));
    }
    Oid::parse(super::output_line(&out.stdout)?)
        .ok_or_else(|| io::Error::other("merge-base 提交号无效"))
}

/// 只读检查本地分支相对主仓当前 HEAD 是否已存在等价补丁提交（基于 `git cherry HEAD <branch>`）。
/// 仅用于向用户展示参考依据，绝不用于自动跳过人工确认。
pub fn has_equivalent_in_head(root: &Path, branch: &str) -> io::Result<bool> {
    let trimmed = branch.trim();
    if !branch_name(trimmed) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "分支名无效"));
    }
    let branch_oid = resolve(root, trimmed)?;
    let head_out = query(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if !head_out.status.success() {
        return Ok(false);
    }
    let head_oid = match Oid::parse(super::output_line(&head_out.stdout)?) {
        Some(oid) => oid,
        None => return Ok(false),
    };
    if ancestor(root, &branch_oid, &head_oid)? {
        return Ok(true);
    }
    let full_ref = format!("refs/heads/{trimmed}");
    let out = query(root, &["cherry", "HEAD", &full_ref])?;
    if !out.status.success() {
        return Err(io::Error::other("无法核对等价补丁提交"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().any(|line| line.starts_with("- ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run_git(dir: &Path, args: &[&str]) -> io::Result<()> {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        Ok(())
    }

    #[test]
    fn rev_list_counts_and_merge_base_reject_bad_args_and_report_commits() -> io::Result<()> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = TempDirGuard(
            std::env::temp_dir().join(format!("gitspace-trees-{}-{nanos}", std::process::id())),
        );
        fs::create_dir_all(&dir.0)?;
        run_git(&dir.0, &["init", "-b", "main"])?;
        fs::write(dir.0.join("a.txt"), "1\n")?;
        run_git(&dir.0, &["add", "a.txt"])?;
        run_git(&dir.0, &["commit", "-m", "base"])?;
        let base = resolve(&dir.0, "main")?;

        run_git(&dir.0, &["checkout", "-b", "task/REQ-1--1"])?;
        fs::write(dir.0.join("b.txt"), "2\n")?;
        run_git(&dir.0, &["add", "b.txt"])?;
        run_git(&dir.0, &["commit", "-m", "feat"])?;

        assert_eq!(rev_list_counts(&dir.0, "main")?, (1, 0));
        assert_eq!(merge_base(&dir.0, "main", "HEAD")?, base);
        assert!(rev_list_counts(&dir.0, "--help").is_err());
        assert!(rev_list_counts(&dir.0, "").is_err());
        assert!(merge_base(&dir.0, "--all", "HEAD").is_err());
        assert!(rev_list_counts(&dir.0, "missing-ref").is_err());
        Ok(())
    }

    #[test]
    fn has_equivalent_in_head_detects_cherry_pick_and_rejects_bad_names() -> io::Result<()> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = TempDirGuard(
            std::env::temp_dir().join(format!("gitspace-cherry-{}-{nanos}", std::process::id())),
        );
        fs::create_dir_all(&dir.0)?;
        run_git(&dir.0, &["init", "-b", "main"])?;
        fs::write(dir.0.join("base.txt"), "base\n")?;
        run_git(&dir.0, &["add", "base.txt"])?;
        run_git(&dir.0, &["commit", "-m", "base"])?;

        run_git(&dir.0, &["checkout", "-b", "task/REQ-100--1"])?;
        fs::write(dir.0.join("feat.txt"), "feature\n")?;
        run_git(&dir.0, &["add", "feat.txt"])?;
        run_git(&dir.0, &["commit", "-m", "feat"])?;
        let feat_oid = resolve(&dir.0, "task/REQ-100--1")?;

        run_git(&dir.0, &["checkout", "main"])?;
        assert!(!has_equivalent_in_head(&dir.0, "task/REQ-100--1")?);
        assert!(has_equivalent_in_head(&dir.0, "--all").is_err());
        assert!(has_equivalent_in_head(&dir.0, "").is_err());

        run_git(&dir.0, &["cherry-pick", feat_oid.as_str()])?;
        assert!(has_equivalent_in_head(&dir.0, "task/REQ-100--1")?);
        Ok(())
    }
}
