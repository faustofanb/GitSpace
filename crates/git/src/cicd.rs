//! 本地 CI/CD 专用的 Git 原语：远端分支拉取、最近提交列表、基于补丁指纹的线上版本对比、
//! 独立部署目录复用同步以及挑提交新建发布分支。
//!
//! 不同于只读浏览器的 `command()`，本模块命令不硬编码 `--git-dir=.git --work-tree=.`，
//! 以兼容主仓、关联工作树及独立未纳管的部署克隆目录；所有写入均关闭钩子、签名与交互提示。

use crate::output_line;
use gitspace_domain::policy::branch_name;
use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// 单笔提交的精简元数据，供发布前挑选提交与线上版本对比使用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitBrief {
    /// 完整对象号（40 或 64 位小写十六进制）。
    pub oid: String,
    /// 短对象号（默认前 8 位）。
    pub short_oid: String,
    /// 父提交完整对象号列表（长度 > 1 表示合并提交）。
    pub parents: Vec<String>,
    /// 作者名称。
    pub author: String,
    /// 作者时间（ISO 8601）。
    pub date_iso: String,
    /// 提交首行主题。
    pub subject: String,
}

/// 某笔提交相对服务器当前运行版本的部署状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitDeployStatus {
    /// 开发分支提交是服务器版本的直接祖先，已精确部署。
    DeployedExact,
    /// 经 `git cherry` 补丁指纹比对，该提交内容已通过 cherry-pick 等方式部署到服务器。
    DeployedPatchMatch,
    /// 开发分支新增或此前剔除、尚未在服务器版本中检测到。
    PendingNew,
    /// 仅服务器版本包含、开发分支未包含的提交。
    ServerOnly,
}

/// 线上版本对比结果中的单条提交项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitCompareItem {
    /// 提交元数据。
    pub commit: CommitBrief,
    /// 部署状态分类。
    pub status: CommitDeployStatus,
    /// 上一次发布记录中是否明确剔除了该提交。
    pub previously_dropped: bool,
    /// 是否为合并提交。
    pub is_merge: bool,
}

/// 开发分支与服务器已部署版本的提交对比报告。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchCompareReport {
    /// 参与对比的开发分支引用。
    pub dev_ref: String,
    /// 开发分支当前完整 OID。
    pub dev_oid: String,
    /// 日志/记录识别出的服务器当前部署 OID（可能为空）。
    pub deployed_oid: Option<String>,
    /// 该部署 OID 是否能在本地对象库中访问。
    pub deployed_reachable: bool,
    /// 按从新到旧排列的开发分支提交及部署状态。
    pub commits: Vec<CommitCompareItem>,
    /// 仅存在于服务器版本而开发分支缺失的提交（按从新到旧，最多 50 笔）。
    pub server_only: Vec<CommitBrief>,
}

/// 组装或同步发布分支时的检出策略。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseCheckoutMode {
    /// 复用独立未纳管的部署克隆目录（不新建工作树，保留 `.gitignore` 依赖与缓存）。
    ReusableDir {
        /// 独立部署目录绝对路径。
        dir: PathBuf,
        /// 是否允许在同步前执行 `git reset --hard` 与 `git clean -fd`（绝不使用 `-x`）。
        allow_clean_reset: bool,
    },
    /// 在指定目录按需创建隔离工作树。
    TempWorktree {
        /// 目标临时工作树路径。
        dir: PathBuf,
    },
    /// 在当前仓库原地检出新建分支（强制要求工作区干净）。
    InPlace,
}

/// 挑提交 cherry-pick 时遇到的冲突明细。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CherryPickConflict {
    /// 触发冲突的源提交完整 OID。
    pub commit_oid: String,
    /// 触发冲突的源提交主题。
    pub subject: String,
    /// 未合并的冲突文件相对路径列表。
    pub conflict_files: Vec<String>,
    /// 冲突发生所在的工作目录。
    pub work_dir: PathBuf,
}

/// 组装挑提交发布分支的最终结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseBranchOutcome {
    /// 发布分支已就绪，可以直接进入构建阶段。
    Ready {
        /// 新建发布分支名。
        branch: String,
        /// 发布分支当前 HEAD 完整 OID。
        oid: String,
        /// 实际用于构建的工作目录。
        work_dir: PathBuf,
        /// 挑提交重放的基线完整 OID。
        base_oid: String,
        /// 实际重放并包含的提交 OID 列表（从旧到新）。
        picked_oids: Vec<String>,
        /// 本次明确剔除的提交 OID 列表。
        dropped_oids: Vec<String>,
    },
    /// 某笔提交重放时出现冲突。
    Conflict(CherryPickConflict),
}

/// 校验完整提交哈希（40 或 64 位十六进制）。
pub fn is_valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 校验远端名称（不含斜杠、空白、控制字符或前导短横线）。
pub fn is_valid_remote_name(remote: &str) -> bool {
    !remote.is_empty()
        && !remote.starts_with('-')
        && !remote.contains('/')
        && !remote.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// 校验修订表达式（仅允许 `HEAD`、完整 OID、本地分支引用、远端分支引用或合法分支短名）。
fn is_valid_rev(rev: &str) -> bool {
    if rev == "HEAD" || is_valid_oid(rev) {
        return true;
    }
    if let Some(rest) = rev.strip_prefix("refs/heads/") {
        return branch_name(rest);
    }
    if let Some(rest) = rev.strip_prefix("refs/remotes/") {
        return rest
            .split_once('/')
            .is_some_and(|(remote, branch)| is_valid_remote_name(remote) && branch_name(branch));
    }
    branch_name(rev)
}

/// 构造 CI/CD 只读 Git 命令（显式禁用可选索引锁，避免与 Git 视图并发争用 `index.lock`）。
fn cicd_git_ro(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = cicd_git(dir, args);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

/// 构造 CI/CD 专用的安全 Git 命令，兼容主仓、关联工作树与独立部署目录。
fn cicd_git(dir: &Path, args: &[&str]) -> Command {
    let mut git = Command::new("git");
    git.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        let safe = std::env::split_paths(&path).filter(|d| d.is_absolute() && !d.starts_with(dir));
        if let Ok(joined) = std::env::join_paths(safe)
            && !joined.is_empty()
        {
            git.env("PATH", joined);
        }
    }
    git.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("LC_ALL", "C")
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            },
            "-c",
            "credential.helper=",
            "-c",
            "core.askPass=",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "merge.autoStash=false",
        ])
        .args(args)
        .stdin(Stdio::null());
    git
}

/// 解析本地或用户全局 Git 身份（剥离仓内 `PATH` 并关闭钩子与网络协议），供无交互提交/拣选显式传入 `-c`。
fn resolve_git_identity(dir: &Path) -> (Option<String>, Option<String>) {
    let read_key = |key: &str| -> Option<String> {
        let mut cmd = Command::new("git");
        if let Some(path) = std::env::var_os("PATH") {
            let safe =
                std::env::split_paths(&path).filter(|d| d.is_absolute() && !d.starts_with(dir));
            if let Ok(joined) = std::env::join_paths(safe)
                && !joined.is_empty()
            {
                cmd.env("PATH", joined);
            }
        }
        let out = cmd
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("LC_ALL", "C")
            .args([
                "--no-pager",
                "--no-replace-objects",
                "-c",
                "core.fsmonitor=false",
                "-c",
                if cfg!(windows) {
                    "core.hooksPath=NUL"
                } else {
                    "core.hooksPath=/dev/null"
                },
                "config",
                "--get",
                key,
            ])
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let v = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!v.is_empty() && !v.chars().any(char::is_control)).then_some(v)
    };
    (read_key("user.name"), read_key("user.email"))
}

/// 构造保留用户 `user.name`/`user.email` 身份的安全 CI/CD Git 命令（用于 commit 与 cherry-pick）。
fn cicd_git_with_identity(dir: &Path, args: &[&str]) -> Command {
    let (name, email) = resolve_git_identity(dir);
    let mut git = cicd_git(dir, &[]);
    if let Some(n) = name {
        git.arg("-c").arg(format!("user.name={n}"));
    }
    if let Some(e) = email {
        git.arg("-c").arg(format!("user.email={e}"));
    }
    git.args(args);
    git
}

/// 构造 CI/CD 专用的联网 Git 命令，保留用户全局配置（凭据助手、SSH 与代理设置），
/// 但剥离仓内 `PATH`、限制传输协议并关闭钩子与交互提示。
fn cicd_net_git(dir: &Path, args: &[&str]) -> Command {
    let mut git = Command::new("git");
    if let Some(path) = std::env::var_os("PATH") {
        let safe = std::env::split_paths(&path).filter(|d| d.is_absolute() && !d.starts_with(dir));
        if let Ok(joined) = std::env::join_paths(safe)
            && !joined.is_empty()
        {
            git.env("PATH", joined);
        }
    }
    git.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "http:https:ssh")
        .env("LC_ALL", "C")
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            },
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "merge.autoStash=false",
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=30",
        ])
        .args(args)
        .stdin(Stdio::null());
    git
}

/// 联网前校验仓本地配置不包含高危执行钩子、filter 或不安全的远端 URL。
fn check_cicd_remote_safety(dir: &Path, remote: &str, push: bool) -> io::Result<()> {
    let bad_flags = if push {
        r"^(remote\..*\.(uploadpack|receivepack|vcs|mirror)|core\.sshcommand|credential\.helper|core\.askpass|filter\..*\.(clean|smudge|process))$"
    } else {
        r"^(remote\..*\.(uploadpack|vcs|mirror)|core\.sshcommand|credential\.helper|core\.askpass|filter\..*\.(clean|smudge|process))$"
    };
    let flags = cicd_git_ro(
        dir,
        &[
            "config",
            "--local",
            "--includes",
            "--name-only",
            "--get-regexp",
            bad_flags,
        ],
    )
    .output()?;
    if flags.status.code() != Some(1) {
        return Err(io::Error::other(
            "仓库本地存在受限 Git 执行配置（filter/uploadpack/sshCommand/credential.helper/core.askPass），已安全拦截",
        ));
    }
    let check_url_cmd = |url_args: &[&str], label: &str| -> io::Result<()> {
        let url_out = cicd_git_ro(dir, url_args).output()?;
        if !url_out.status.success() {
            return Err(io::Error::other(format!(
                "无法读取远端 `{remote}` 的 {label} URL，已按安全策略拦截联网操作"
            )));
        }
        let mut saw_url = false;
        for line in String::from_utf8_lossy(&url_out.stdout).lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            saw_url = true;
            if !crate::actions::is_safe_remote_url(trimmed) {
                return Err(io::Error::other(
                    "远端 URL 协议或格式存在风险，已安全拦截联网操作",
                ));
            }
        }
        if !saw_url {
            return Err(io::Error::other(format!(
                "远端 `{remote}` 缺少有效的 {label} URL，已安全拦截联网操作"
            )));
        }
        Ok(())
    };
    check_url_cmd(&["remote", "get-url", "--all", remote], "抓取")?;
    if push {
        check_url_cmd(&["remote", "get-url", "--push", "--all", remote], "推送")?;
    }
    Ok(())
}

/// 安全采集 `HEAD^{tree}` OID 与脏/未跟踪文件集合（供构建指纹缓存使用，复用加固 Git 配置）。
pub fn read_tree_and_dirty_files(
    work_dir: &Path,
) -> Option<(String, std::collections::BTreeSet<String>)> {
    let tree_out = cicd_git_ro(
        work_dir,
        &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
    )
    .output()
    .ok()?;
    if !tree_out.status.success() {
        return None;
    }
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_owned();
    if tree_oid.is_empty() {
        return None;
    }
    let st_out = cicd_git_ro(work_dir, &["status", "--porcelain=v1", "-z", "-uall"])
        .output()
        .ok()?;
    if !st_out.status.success() {
        return None;
    }
    let mut dirty = std::collections::BTreeSet::new();
    let mut parts = st_out.stdout.split(|&b| b == 0);
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        if !path.is_empty() {
            dirty.insert(path);
        }
        if (x == b'R' || x == b'C')
            && let Some(orig) = parts.next()
        {
            let orig_path = String::from_utf8_lossy(orig).into_owned();
            if !orig_path.is_empty() {
                dirty.insert(orig_path);
            }
        }
    }
    Some((tree_oid, dirty))
}

/// 提取脱敏后的 Git 失败消息，并给出可读的中文错误分类。
fn git_err(prefix: &str, out: &Output) -> io::Error {
    io::Error::other(crate::format_git_failure(
        prefix,
        out.status,
        &out.stderr,
        &out.stdout,
    ))
}

/// 主检出构建前自动拉取远程代码的结果摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrimaryPullResult {
    /// 当前检出的本地分支短名。
    pub branch: String,
    /// 实际使用的远端名。
    pub remote: String,
    /// 实际拉取的远端分支短名。
    pub remote_branch: String,
    /// 拉取前的 HEAD 完整提交 OID。
    pub before_oid: String,
    /// 拉取后的 HEAD 完整提交 OID。
    pub after_oid: String,
    /// 是否实际快进更新了本地提交。
    pub updated: bool,
    /// 未更新时本地相对远端领先的提交数（仅领先且未分叉时大于 0）。
    pub ahead_count: usize,
    /// 拉取前是否按策略自动丢弃了工作区未提交变更。
    pub discarded_dirty: bool,
}

/// 丢弃目标工作树的已跟踪修改与未跟踪普通文件（保留 `.gitignore` 忽略的依赖、缓存与本地配置）。
pub fn discard_worktree_changes(dir: &Path) -> io::Result<()> {
    if !dir.join(".git").exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("目录不是有效 Git 工作树 · {}", dir.display()),
        ));
    }
    let reset = cicd_git(dir, &["reset", "--hard", "HEAD"]).output()?;
    if !reset.status.success() {
        return Err(git_err("丢弃已跟踪变更失败", &reset));
    }
    // 严格禁止 `-x`，防止误删 `.gitignore` 中的 node_modules、target、.turbo 或本地 .env。
    let clean = cicd_git(dir, &["clean", "-fd"]).output()?;
    if !clean.status.success() {
        return Err(git_err("清理未跟踪文件失败", &clean));
    }
    Ok(())
}

/// 在 Unix 上为子进程创建独立进程组，便于中止时一次性回收整个子进程树。
fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// 终止子进程及其整个进程组，防止孙进程持续占用管道造成等待卡顿。
fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 1 {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 执行可响应取消标志、有界采集（16 MiB）与硬超时的外部命令（独立进程组回收）。
fn run_cmd_with_cancel(cmd: &mut Command, cancel: Option<&AtomicBool>) -> io::Result<Output> {
    if cancel.is_some_and(|f| f.load(Ordering::Acquire)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }
    const MAX_CAP: u64 = 16 * 1024 * 1024;
    let timeout = crate::NETWORK_TIMEOUT;
    configure_process_group(cmd);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_handle = stdout.map(|s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.take(MAX_CAP).read_to_end(&mut buf);
            buf
        })
    });
    let err_handle = stderr.map(|s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.take(MAX_CAP).read_to_end(&mut buf);
            buf
        })
    });
    let started = std::time::Instant::now();
    let status = loop {
        if cancel.is_some_and(|f| f.load(Ordering::Acquire)) {
            kill_process_group(&mut child);
            drop(out_handle);
            drop(err_handle);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
        }
        if started.elapsed() >= timeout {
            kill_process_group(&mut child);
            drop(out_handle);
            drop(err_handle);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("CI/CD Git 命令执行超时（超过 {} 秒）", timeout.as_secs()),
            ));
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout_bytes = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr_bytes = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Output {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

/// 只读探测主检出构建前拉取将使用的目标分支、远端与脏状态，绝不触网或改写磁盘。
pub fn inspect_primary_pull_target(
    repo_dir: &Path,
    fallback_remote: &str,
) -> io::Result<(String, String, String, bool)> {
    let branch = current_branch_short(repo_dir).ok_or_else(|| {
        io::Error::other(
            "主检出当前处于游离 HEAD 状态，无法自动拉取远程代码；请先切换至本地分支或关闭「主检出构建前拉取」",
        )
    })?;
    let dirty = !is_worktree_clean(repo_dir)?;
    let (remote, remote_branch) = resolve_pull_remote_target(repo_dir, &branch, fallback_remote)?;
    Ok((branch, remote, remote_branch, dirty))
}

/// 解析当前分支对应的 `(远端名, 远端分支名)`，优先使用上游跟踪配置，其次回退 `fallback_remote`。
fn resolve_pull_remote_target(
    repo_dir: &Path,
    branch: &str,
    fallback_remote: &str,
) -> io::Result<(String, String)> {
    let up_out = cicd_git(
        repo_dir,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .output()?;
    if up_out.status.success() {
        let up = String::from_utf8_lossy(&up_out.stdout).trim().to_owned();
        if let Some((rem, rem_br)) = up.split_once('/')
            && is_valid_remote_name(rem)
            && branch_name(rem_br)
        {
            return Ok((rem.to_owned(), rem_br.to_owned()));
        }
    }
    let fallback = fallback_remote.trim();
    if !fallback.is_empty() && is_valid_remote_name(fallback) {
        let check = cicd_git(repo_dir, &["remote", "get-url", "--", fallback]).output()?;
        if check.status.success() {
            return Ok((fallback.to_owned(), branch.to_owned()));
        }
    }
    Err(io::Error::other(format!(
        "分支「{branch}」未配置上游远端且远端「{fallback}」不可用，无法自动拉取"
    )))
}

/// 在主检出分支上安全执行快进拉取远程最新代码（游离 HEAD、脏工作区或分叉时明确拦截）。
pub fn pull_primary_checkout(
    repo_dir: &Path,
    fallback_remote: &str,
) -> io::Result<PrimaryPullResult> {
    pull_primary_checkout_with_options(repo_dir, fallback_remote, false, None)
}

/// 在主检出分支上执行快进拉取远程最新代码，支持按策略先丢弃未提交变更与响应协作取消。
pub fn pull_primary_checkout_with_options(
    repo_dir: &Path,
    fallback_remote: &str,
    discard_dirty: bool,
    cancel: Option<&AtomicBool>,
) -> io::Result<PrimaryPullResult> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }
    let branch = current_branch_short(repo_dir).ok_or_else(|| {
        io::Error::other(
            "主检出当前处于游离 HEAD 状态，无法自动拉取远程代码；请先切换至本地分支或关闭「主检出构建前拉取」",
        )
    })?;
    let mut discarded_dirty = false;
    if !is_worktree_clean(repo_dir)? {
        if discard_dirty {
            discard_worktree_changes(repo_dir)?;
            discarded_dirty = true;
        } else {
            return Err(io::Error::other(
                "主检出存在未提交变更，为保护本地代码已阻止自动拉取；请先提交、储藏或丢弃变更，或调整未提交变更策略",
            ));
        }
    }
    let (remote, remote_branch) = resolve_pull_remote_target(repo_dir, &branch, fallback_remote)?;
    check_cicd_remote_safety(repo_dir, &remote, false)?;
    let before_oid = resolve_commit_oid(repo_dir, "HEAD")?;
    let refspec = format!("+refs/heads/{remote_branch}:refs/remotes/{remote}/{remote_branch}");
    let mut fetch_cmd = cicd_net_git(
        repo_dir,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            &remote,
            &refspec,
        ],
    );
    let fetch_out = run_cmd_with_cancel(&mut fetch_cmd, cancel)?;
    if !fetch_out.status.success() {
        return Err(git_err(
            &format!("拉取远端分支 {remote}/{remote_branch}"),
            &fetch_out,
        ));
    }
    let tracking = format!("refs/remotes/{remote}/{remote_branch}");
    let fetched_oid = resolve_commit_oid(repo_dir, &tracking)?;
    if fetched_oid == before_oid {
        return Ok(PrimaryPullResult {
            branch,
            remote,
            remote_branch,
            before_oid: before_oid.clone(),
            after_oid: before_oid,
            updated: false,
            ahead_count: 0,
            discarded_dirty,
        });
    }
    let merge_out = cicd_git(
        repo_dir,
        &["merge", "--ff-only", "--no-overwrite-ignore", &fetched_oid],
    )
    .output()?;
    if !merge_out.status.success() {
        let range = format!("HEAD...{fetched_oid}");
        if let Ok(lr_out) =
            cicd_git(repo_dir, &["rev-list", "--left-right", "--count", &range]).output()
            && lr_out.status.success()
        {
            let text = String::from_utf8_lossy(&lr_out.stdout);
            let mut parts = text.split_whitespace();
            if let (Some(a_str), Some(b_str)) = (parts.next(), parts.next())
                && let (Ok(ahead), Ok(behind)) = (a_str.parse::<usize>(), b_str.parse::<usize>())
                && ahead > 0
                && behind > 0
            {
                return Err(io::Error::other(format!(
                    "主检出分支「{branch}」与远端「{remote}/{remote_branch}」已分叉（本地领先 {ahead} 笔、落后 {behind} 笔），无法安全快进拉取；请先在 Git 页面手动拉取合并后再构建"
                )));
            }
        }
        return Err(git_err("快进合并主检出分支", &merge_out));
    }
    let after_oid = resolve_commit_oid(repo_dir, "HEAD")?;
    let updated = after_oid != before_oid;
    let ahead_count = if !updated {
        let range = format!("{fetched_oid}..HEAD");
        cicd_git(repo_dir, &["rev-list", "--count", &range])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0)
    } else {
        0
    };
    Ok(PrimaryPullResult {
        branch,
        remote,
        remote_branch,
        before_oid,
        after_oid,
        updated,
        ahead_count,
        discarded_dirty,
    })
}

/// 从远端抓取指定分支到本地跟踪引用，并返回远端最新完整提交 OID。
pub fn fetch_remote_branch(repo_dir: &Path, remote: &str, branch: &str) -> io::Result<String> {
    fetch_remote_branch_with_cancel(repo_dir, remote, branch, None)
}

/// 从远端抓取指定分支到本地跟踪引用（支持协作式取消），并返回远端最新完整提交 OID。
pub fn fetch_remote_branch_with_cancel(
    repo_dir: &Path,
    remote: &str,
    branch: &str,
    cancel: Option<&AtomicBool>,
) -> io::Result<String> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }
    if !is_valid_remote_name(remote) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("远端名称无效 · {remote}"),
        ));
    }
    if !branch_name(branch) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("分支名称无效 · {branch}"),
        ));
    }
    let check = cicd_git(repo_dir, &["remote", "get-url", "--", remote]).output()?;
    if !check.status.success() {
        return Err(git_err(
            &format!("远端「{remote}」不存在或不可读取"),
            &check,
        ));
    }
    check_cicd_remote_safety(repo_dir, remote, false)?;
    let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
    let mut fetch_cmd = cicd_net_git(
        repo_dir,
        &["fetch", "--no-tags", "--prune", "--", remote, &refspec],
    );
    let out = run_cmd_with_cancel(&mut fetch_cmd, cancel)?;
    if !out.status.success() {
        return Err(git_err(
            &format!("拉取远端分支 {remote}/{branch} 失败"),
            &out,
        ));
    }
    let tracking = format!("refs/remotes/{remote}/{branch}");
    resolve_commit_oid(repo_dir, &tracking)
}

/// 将已校验的修订解析为完整小写提交 OID。
pub fn resolve_commit_oid(repo_dir: &Path, rev: &str) -> io::Result<String> {
    if !is_valid_rev(rev) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("无效的 Git 引用 · {rev}"),
        ));
    }
    let spec = format!("{rev}^{{commit}}");
    let out = cicd_git(
        repo_dir,
        &["rev-parse", "--verify", "--end-of-options", &spec],
    )
    .output()?;
    if !out.status.success() {
        return Err(git_err(&format!("无法解析提交 · {rev}"), &out));
    }
    let oid = output_line(&out.stdout)?.to_ascii_lowercase();
    if !is_valid_oid(&oid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("解析结果不是有效提交 OID · {rev}"),
        ));
    }
    Ok(oid)
}

/// 判断提交 OID 是否在当前仓库对象库中可达。
fn commit_exists(repo_dir: &Path, oid: &str) -> bool {
    if !is_valid_oid(oid) {
        return false;
    }
    let spec = format!("{oid}^{{commit}}");
    cicd_git(repo_dir, &["cat-file", "-e", &spec])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 读取 `git log --no-notes --topo-order -z --pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%s` 的输出。
fn parse_commit_log(raw: &[u8]) -> io::Result<Vec<CommitBrief>> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(raw);
    let parts: Vec<&str> = text
        .strip_suffix('\0')
        .unwrap_or(text.as_ref())
        .split('\0')
        .collect();
    if parts.len() == 1 && parts[0].trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut commits = Vec::new();
    let mut idx = 0;
    while idx + 4 < parts.len() {
        let oid = parts[idx]
            .trim_start_matches(['\n', '\r'])
            .trim()
            .to_ascii_lowercase();
        let parents_raw = parts[idx + 1].trim();
        let author = parts[idx + 2].to_owned();
        let date_iso = parts[idx + 3].to_owned();
        let subject = parts[idx + 4].trim_end_matches(['\r', '\n']).to_owned();
        idx += 5;
        if !is_valid_oid(&oid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "提交日志包含无效对象号",
            ));
        }
        let parents: Vec<String> = parents_raw
            .split_whitespace()
            .filter(|s| is_valid_oid(s))
            .map(str::to_ascii_lowercase)
            .collect();
        let short_oid = oid[..oid.len().min(8)].to_owned();
        commits.push(CommitBrief {
            oid,
            short_oid,
            parents,
            author,
            date_iso,
            subject,
        });
    }
    Ok(commits)
}

/// 解析 `git cherry <upstream> <head>` 输出，返回 `(补丁已匹配 OID 集合, 未匹配 OID 集合)`。
fn parse_cherry_output(raw: &[u8]) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut matched = BTreeSet::new();
    let mut unmatched = BTreeSet::new();
    for line in String::from_utf8_lossy(raw).lines() {
        let trimmed = line.trim();
        if let Some(oid) = trimmed.strip_prefix("- ").map(str::trim)
            && is_valid_oid(oid)
        {
            matched.insert(oid.to_ascii_lowercase());
        } else if let Some(oid) = trimmed.strip_prefix("+ ").map(str::trim)
            && is_valid_oid(oid)
        {
            unmatched.insert(oid.to_ascii_lowercase());
        }
    }
    (matched, unmatched)
}

/// 列出指定修订最近的提交（从新到旧，最多 200 条）。
pub fn list_recent_commits(
    repo_dir: &Path,
    rev: &str,
    limit: usize,
) -> io::Result<Vec<CommitBrief>> {
    let oid = resolve_commit_oid(repo_dir, rev)?;
    let count = format!("--max-count={}", limit.clamp(1, 200));
    let out = cicd_git_ro(
        repo_dir,
        &[
            "log",
            "--no-notes",
            "--topo-order",
            &count,
            "-z",
            "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%s",
            &oid,
            "--",
        ],
    )
    .output()?;
    if !out.status.success() {
        return Err(git_err("读取最近提交历史失败", &out));
    }
    parse_commit_log(&out.stdout)
}

/// 对比开发分支与服务器当前部署版本，区分精确已部署、补丁匹配已部署、新增待部署与历史剔除提交。
pub fn compare_branch_with_deployed(
    repo_dir: &Path,
    dev_ref: &str,
    deployed_oid: Option<&str>,
    previously_dropped: &[String],
    limit: usize,
) -> io::Result<BranchCompareReport> {
    let dev_oid = resolve_commit_oid(repo_dir, dev_ref)?;
    let recent = list_recent_commits(repo_dir, &dev_oid, limit)?;
    let dropped_set: BTreeSet<String> = previously_dropped
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();

    let clean_deployed = deployed_oid
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let reachable = clean_deployed
        .as_deref()
        .is_some_and(|oid| commit_exists(repo_dir, oid));

    let mut ahead_set = BTreeSet::new();
    let mut patch_matched = BTreeSet::new();
    let mut server_only = Vec::new();

    if reachable && let Some(dep_oid) = clean_deployed.as_deref() {
        let range_spec = format!("{dep_oid}..{dev_oid}");
        let rev_out = cicd_git(repo_dir, &["rev-list", &range_spec]).output()?;
        if !rev_out.status.success() {
            return Err(git_err("计算开发分支与线上版本差异提交失败", &rev_out));
        }
        for line in String::from_utf8_lossy(&rev_out.stdout).lines() {
            let oid = line.trim().to_ascii_lowercase();
            if is_valid_oid(&oid) {
                ahead_set.insert(oid);
            }
        }

        let cherry_out = cicd_git(repo_dir, &["cherry", dep_oid, &dev_oid]).output()?;
        if cherry_out.status.success() {
            let (matched, _) = parse_cherry_output(&cherry_out.stdout);
            patch_matched = matched;
        }

        let srv_out = cicd_git(
            repo_dir,
            &[
                "log",
                "--no-notes",
                "--max-count=50",
                "-z",
                "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%s",
                dep_oid,
                "--not",
                &dev_oid,
                "--",
            ],
        )
        .output()?;
        if srv_out.status.success() {
            let srv_commits = parse_commit_log(&srv_out.stdout).unwrap_or_default();
            let srv_cherry = cicd_git(repo_dir, &["cherry", &dev_oid, dep_oid]).output()?;
            let srv_matched = if srv_cherry.status.success() {
                parse_cherry_output(&srv_cherry.stdout).0
            } else {
                BTreeSet::new()
            };
            server_only = srv_commits
                .into_iter()
                .filter(|c| !srv_matched.contains(&c.oid))
                .collect();
        }
    }

    let commits = recent
        .into_iter()
        .map(|commit| {
            let status = if !reachable {
                CommitDeployStatus::PendingNew
            } else if !ahead_set.contains(&commit.oid) {
                CommitDeployStatus::DeployedExact
            } else if patch_matched.contains(&commit.oid) {
                CommitDeployStatus::DeployedPatchMatch
            } else {
                CommitDeployStatus::PendingNew
            };
            let previously_dropped = dropped_set.contains(&commit.oid);
            let is_merge = commit.parents.len() > 1;
            CommitCompareItem {
                commit,
                status,
                previously_dropped,
                is_merge,
            }
        })
        .collect();

    Ok(BranchCompareReport {
        dev_ref: dev_ref.to_owned(),
        dev_oid,
        deployed_oid: clean_deployed,
        deployed_reachable: reachable,
        commits,
        server_only,
    })
}

/// 校验目录工作树是否干净（忽略 `.gitignore` 内的依赖与缓存）。
fn is_worktree_clean(dir: &Path) -> io::Result<bool> {
    let out = cicd_git_ro(dir, &["status", "--porcelain", "--untracked-files=normal"]).output()?;
    if !out.status.success() {
        return Err(git_err("检查工作区状态失败", &out));
    }
    Ok(out.stdout.is_empty())
}

/// 准备干净的部署目录（仅在明确授权 `allow_clean_reset` 时执行 `reset --hard` 与 `clean -fd`，绝不使用 `-x`）。
fn prepare_clean_dir(dir: &Path, allow_clean_reset: bool) -> io::Result<()> {
    if !dir.join(".git").exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("独立部署目录不是有效 Git 仓库 · {}", dir.display()),
        ));
    }
    if allow_clean_reset {
        let reset = cicd_git(dir, &["reset", "--hard"]).output()?;
        if !reset.status.success() {
            return Err(git_err("重置独立部署目录失败", &reset));
        }
        let clean = cicd_git(dir, &["clean", "-fd"]).output()?;
        if !clean.status.success() {
            return Err(git_err("清理独立部署目录未跟踪文件失败", &clean));
        }
    } else if !is_worktree_clean(dir)? {
        return Err(io::Error::other(format!(
            "独立部署目录存在未提交修改，未授权自动清理 · {}",
            dir.display()
        )));
    }
    Ok(())
}

/// 同步独立未纳管部署目录到目标分支与完整 OID（保留 `.gitignore` 中的 `node_modules`/构建缓存）。
pub fn sync_reusable_deploy_dir(
    deploy_dir: &Path,
    branch: &str,
    target_oid: &str,
    allow_clean_reset: bool,
) -> io::Result<String> {
    if !branch_name(branch) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("分支名称无效 · {branch}"),
        ));
    }
    let clean_oid = target_oid.trim().to_ascii_lowercase();
    if !is_valid_oid(&clean_oid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("目标提交号无效 · {target_oid}"),
        ));
    }
    prepare_clean_dir(deploy_dir, allow_clean_reset)?;
    let out = cicd_git(deploy_dir, &["checkout", "-B", branch, &clean_oid]).output()?;
    if !out.status.success() {
        return Err(git_err(&format!("切换部署目录分支至 {branch} 失败"), &out));
    }
    let head = resolve_commit_oid(deploy_dir, "HEAD")?;
    if head != clean_oid {
        return Err(io::Error::other(format!(
            "部署目录同步后 HEAD 与目标不一致（期望 {clean_oid}，实际 {head}）"
        )));
    }
    Ok(head)
}

/// 检查本地分支是否已存在。
fn branch_exists(repo_dir: &Path, branch: &str) -> io::Result<bool> {
    let full = format!("refs/heads/{branch}");
    let out = cicd_git(repo_dir, &["show-ref", "--verify", "--quiet", &full]).output()?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(git_err("检查本地分支是否存在失败", &out)),
    }
}

/// 查询当前未合并的冲突文件清单。
fn list_conflict_files(work_dir: &Path) -> Vec<String> {
    cicd_git(work_dir, &["diff", "--name-only", "--diff-filter=U"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// 读取当前分支短名（若为游离 HEAD 则返回 `None`）。
fn current_branch_short(dir: &Path) -> Option<String> {
    let out = cicd_git_ro(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = output_line(&out.stdout).ok()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// 基于开发分支 OID 与需要剔除的提交集合，组装命名本地发布分支。
///
/// 策略说明：
/// - 若 `dropped_oids` 为空，则直接以 `dev_oid` 创建新发布分支。
/// - 否则定位 `recent_commits_newest_first` 中最旧的被剔除提交，以其第一父提交作为基线，
///   将基线之后未剔除的提交按从旧到新顺序逐笔 `cherry-pick --no-edit -x`。
/// - 待重放提交中若包含合并提交（`parents.len() > 1`），拒绝盲目重放并返回明确错误。
#[allow(clippy::too_many_arguments)]
pub fn assemble_selective_release_branch(
    repo_dir: &Path,
    checkout_mode: &ReleaseCheckoutMode,
    dev_oid: &str,
    recent_commits_newest_first: &[CommitBrief],
    dropped_oids: &BTreeSet<String>,
    new_branch_name: &str,
    abort_on_conflict: bool,
) -> io::Result<ReleaseBranchOutcome> {
    if !branch_name(new_branch_name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("新建发布分支名无效 · {new_branch_name}"),
        ));
    }
    let clean_dev_oid = dev_oid.trim().to_ascii_lowercase();
    if !is_valid_oid(&clean_dev_oid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("开发分支提交号无效 · {dev_oid}"),
        ));
    }

    let target_repo = match checkout_mode {
        ReleaseCheckoutMode::ReusableDir { dir, .. } => dir.as_path(),
        ReleaseCheckoutMode::TempWorktree { .. } | ReleaseCheckoutMode::InPlace => repo_dir,
    };
    if branch_exists(target_repo, new_branch_name)? {
        return Err(io::Error::other(format!(
            "发布分支已存在，拒绝覆盖 · {new_branch_name}"
        )));
    }

    let norm_dropped: BTreeSet<String> = dropped_oids
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    let (base_oid, to_pick) = if norm_dropped.is_empty() {
        (clean_dev_oid.clone(), Vec::new())
    } else {
        let mut oldest_idx: Option<usize> = None;
        for oid in &norm_dropped {
            let Some(pos) = recent_commits_newest_first
                .iter()
                .position(|c| &c.oid == oid)
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("待剔除提交不在当前对比窗口内，请扩大加载范围或刷新 · {oid}"),
                ));
            };
            oldest_idx = Some(oldest_idx.map_or(pos, |cur| cur.max(pos)));
        }
        let Some(oldest) = oldest_idx else {
            return Err(io::Error::other("无法定位待剔除提交基线"));
        };
        let oldest_commit = &recent_commits_newest_first[oldest];
        let Some(parent) = oldest_commit.parents.first() else {
            return Err(io::Error::other(format!(
                "根提交无法剔除 · {} {}",
                oldest_commit.short_oid, oldest_commit.subject
            )));
        };
        let mut pick_list: Vec<&CommitBrief> = recent_commits_newest_first[..oldest]
            .iter()
            .filter(|c| !norm_dropped.contains(&c.oid))
            .collect();
        pick_list.reverse();
        if let Some(merge_c) = pick_list.iter().find(|c| c.parents.len() > 1) {
            return Err(io::Error::other(format!(
                "待重放范围包含合并提交，拒绝自动 cherry-pick · {} {}",
                merge_c.short_oid, merge_c.subject
            )));
        }
        (parent.clone(), pick_list)
    };

    let prev_branch_in_place = if matches!(checkout_mode, ReleaseCheckoutMode::InPlace) {
        current_branch_short(repo_dir)
    } else {
        None
    };
    let prev_oid_in_place = if matches!(checkout_mode, ReleaseCheckoutMode::InPlace) {
        resolve_commit_oid(repo_dir, "HEAD").ok()
    } else {
        None
    };

    let work_dir = match checkout_mode {
        ReleaseCheckoutMode::ReusableDir {
            dir,
            allow_clean_reset,
        } => {
            prepare_clean_dir(dir, *allow_clean_reset)?;
            let out = cicd_git(dir, &["checkout", "-b", new_branch_name, &base_oid]).output()?;
            if !out.status.success() {
                return Err(git_err(
                    &format!("在部署目录创建发布分支 {new_branch_name} 失败"),
                    &out,
                ));
            }
            dir.clone()
        }
        ReleaseCheckoutMode::TempWorktree { dir } => {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let dir_str = dir.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "临时工作树路径非 UTF-8")
            })?;
            let out = cicd_git(
                repo_dir,
                &[
                    "worktree",
                    "add",
                    "--no-track",
                    "-b",
                    new_branch_name,
                    "--",
                    dir_str,
                    &base_oid,
                ],
            )
            .output()?;
            if !out.status.success() {
                return Err(git_err(
                    &format!("创建发布分支工作树 {new_branch_name} 失败"),
                    &out,
                ));
            }
            dir.clone()
        }
        ReleaseCheckoutMode::InPlace => {
            if !is_worktree_clean(repo_dir)? {
                return Err(io::Error::other(
                    "当前工作区存在未提交改动，拒绝原地新建并切换发布分支",
                ));
            }
            let out =
                cicd_git(repo_dir, &["checkout", "-b", new_branch_name, &base_oid]).output()?;
            if !out.status.success() {
                return Err(git_err(
                    &format!("原地创建发布分支 {new_branch_name} 失败"),
                    &out,
                ));
            }
            repo_dir.to_path_buf()
        }
    };

    let mut picked_oids = Vec::with_capacity(to_pick.len());
    for commit in to_pick {
        let out =
            cicd_git_with_identity(&work_dir, &["cherry-pick", "--no-edit", "-x", &commit.oid])
                .output()?;
        if !out.status.success() {
            let conflict_files = list_conflict_files(&work_dir);
            if abort_on_conflict {
                let _ = cicd_git(&work_dir, &["cherry-pick", "--abort"]).output();
                match checkout_mode {
                    ReleaseCheckoutMode::TempWorktree { dir } => {
                        let _ = crate::remove_detached_worktree(repo_dir, dir);
                        let _ = delete_local_branch(repo_dir, new_branch_name);
                    }
                    ReleaseCheckoutMode::ReusableDir { dir, .. } => {
                        let _ = detach_head(dir);
                        let _ = delete_local_branch(dir, new_branch_name);
                    }
                    ReleaseCheckoutMode::InPlace => {
                        if let Some(prev) = prev_branch_in_place.as_deref() {
                            let _ = cicd_git(repo_dir, &["checkout", prev]).output();
                        } else if let Some(oid) = prev_oid_in_place.as_deref() {
                            let _ = cicd_git(repo_dir, &["checkout", "--detach", oid]).output();
                        } else {
                            let _ = detach_head(repo_dir);
                        }
                        let _ = delete_local_branch(repo_dir, new_branch_name);
                    }
                }
            }
            if conflict_files.is_empty() {
                return Err(git_err(
                    &format!("重放提交 {} {} 失败", commit.short_oid, commit.subject),
                    &out,
                ));
            }
            return Ok(ReleaseBranchOutcome::Conflict(CherryPickConflict {
                commit_oid: commit.oid.clone(),
                subject: commit.subject.clone(),
                conflict_files,
                work_dir,
            }));
        }
        picked_oids.push(commit.oid.clone());
    }

    let head_oid = resolve_commit_oid(&work_dir, "HEAD")?;
    let mut dropped_list: Vec<String> = norm_dropped.into_iter().collect();
    dropped_list.sort();

    Ok(ReleaseBranchOutcome::Ready {
        branch: new_branch_name.to_owned(),
        oid: head_oid,
        work_dir,
        base_oid,
        picked_oids,
        dropped_oids: dropped_list,
    })
}

/// 在指定临时目录按完整提交 OID 创建游离工作树，用于精确隔离打包远端最新提交而不改动本地分支。
pub fn add_detached_worktree_at_oid(
    repo_root: &Path,
    target_dir: &Path,
    oid: &str,
) -> io::Result<String> {
    let clean_oid = oid.trim().to_ascii_lowercase();
    if !is_valid_oid(&clean_oid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("无效的提交号 · {oid}"),
        ));
    }
    if !commit_exists(repo_root, &clean_oid) {
        return Err(io::Error::other(format!("提交对象不存在 · {clean_oid}")));
    }
    if let Some(parent) = target_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let target_str = target_dir
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "临时工作树路径非 UTF-8"))?;
    let out = cicd_git(
        repo_root,
        &["worktree", "add", "--detach", "--", target_str, &clean_oid],
    )
    .output()?;
    if !out.status.success() {
        return Err(git_err("按提交号创建隔离工作树失败", &out));
    }
    Ok(clean_oid)
}

/// 将指定工作目录的 HEAD 设为游离态，用于在删除临时发布分支前安全释放检出占用。
pub fn detach_head(repo_dir: &Path) -> io::Result<()> {
    let out = cicd_git(repo_dir, &["checkout", "--detach", "HEAD"]).output()?;
    if !out.status.success() {
        return Err(git_err("解除分支检出占用失败", &out));
    }
    Ok(())
}

/// 删除未被任何工作树检出的本地分支。
pub fn delete_local_branch(repo_dir: &Path, branch: &str) -> io::Result<()> {
    if !branch_name(branch) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("分支名称无效 · {branch}"),
        ));
    }
    let full = format!("refs/heads/{branch}");
    let list = cicd_git_ro(repo_dir, &["worktree", "list", "--porcelain", "-z"]).output()?;
    if list.status.success() {
        let target_marker = format!("branch {full}");
        let checked_out = list
            .stdout
            .split(|b| *b == 0)
            .any(|field| field == target_marker.as_bytes());
        if checked_out {
            return Err(io::Error::other(format!(
                "分支 {branch} 当前仍被某个工作树检出，拒绝删除"
            )));
        }
    }
    let out = cicd_git(repo_dir, &["branch", "-D", "--", branch]).output()?;
    if !out.status.success() {
        return Err(git_err(&format!("删除本地分支 {branch} 失败"), &out));
    }
    Ok(())
}

/// 安全删除临时发布分支：仅当 `repo_dir` 当前 HEAD 正好检出该临时分支时才先游离 HEAD，避免误改主仓分支。
pub fn delete_temp_release_branch_safe(repo_dir: &Path, branch: &str) -> io::Result<()> {
    if !branch_name(branch) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("分支名称无效 · {branch}"),
        ));
    }
    if let Ok((cur_branch, _, _)) = crate::head_status(repo_dir)
        && cur_branch == branch
    {
        detach_head(repo_dir)?;
    }
    delete_local_branch(repo_dir, branch)
}

/// 校验单文件相对路径（拒绝空路径、绝对路径与 `..` 路径穿越）。
fn validate_rel_file(rel_file: &str) -> io::Result<&str> {
    let trimmed = rel_file.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "待提交文件路径不能为空",
        ));
    }
    let p = Path::new(trimmed);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("待提交文件路径必须是无 `..` 的仓内相对路径 · {trimmed}"),
        ));
    }
    Ok(trimmed)
}

/// 将指定单文件原子暂存、提交并可取消地推送至 `remote` 的 `branch`（错误自动脱敏）。
pub fn commit_and_push_single_file(
    cwd: &Path,
    rel_file: &str,
    message: &str,
    remote: &str,
    branch: &str,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    let clean_file = validate_rel_file(rel_file)?;
    if !is_valid_remote_name(remote) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("远端名称无效 · {remote}"),
        ));
    }
    if !branch_name(branch) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("目标分支名称无效 · {branch}"),
        ));
    }
    let msg = message.trim();
    if msg.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "提交信息不能为空",
        ));
    }

    let mut add_cmd = cicd_git(cwd, &["add", "--", clean_file]);
    let add_out = run_cmd_with_cancel(&mut add_cmd, cancel)?;
    if !add_out.status.success() {
        return Err(git_err(
            &format!("暂存版本文件 {clean_file} 失败"),
            &add_out,
        ));
    }

    let mut commit_cmd = cicd_git_with_identity(cwd, &["commit", "-m", msg, "--", clean_file]);
    let commit_out = run_cmd_with_cancel(&mut commit_cmd, cancel)?;
    if !commit_out.status.success() {
        return Err(git_err(
            &format!("提交版本文件 {clean_file} 失败"),
            &commit_out,
        ));
    }

    check_cicd_remote_safety(cwd, remote, true)?;
    let refspec = format!("HEAD:{branch}");
    let mut push_cmd = cicd_net_git(cwd, &["push", "--", remote, &refspec]);
    let push_out = run_cmd_with_cancel(&mut push_cmd, cancel)?;
    if !push_out.status.success() {
        return Err(git_err(
            &format!("推送版本升位至 {remote}/{branch} 失败"),
            &push_out,
        ));
    }

    let mut st_cmd = cicd_git(cwd, &["status", "--porcelain", "--", clean_file]);
    let st_out = run_cmd_with_cancel(&mut st_cmd, cancel)?;
    if !st_out.status.success() {
        return Err(git_err("核验版本文件提交状态失败", &st_out));
    }
    if !String::from_utf8_lossy(&st_out.stdout).trim().is_empty() {
        return Err(io::Error::other(format!(
            "版本文件 {clean_file} 提交后仍存在未提交改动"
        )));
    }
    Ok(())
}

/// 列出仓库中所有已跟踪及未忽略的未跟踪文件（NUL 分隔），供内容指纹构建缓存使用。
pub fn list_tracked_and_untracked_files(repo_dir: &Path) -> io::Result<Vec<String>> {
    let out = cicd_git_ro(
        repo_dir,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    )
    .output()?;
    if !out.status.success() {
        return Err(git_err("枚举仓库文件清单失败", &out));
    }
    let mut files = Vec::new();
    for entry in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        if let Ok(s) = std::str::from_utf8(entry) {
            files.push(s.to_owned());
        }
    }
    Ok(files)
}

/// 单条工作区未提交变更项（由 `git status --porcelain=v1 -z -uall` 解析）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyEntry {
    /// 仓库相对路径（统一使用 `/` 分隔符）。
    pub path: String,
    /// 是否包含暂存区（index）变更。
    pub staged: bool,
    /// 是否包含工作区（working tree）未暂存变更。
    pub unstaged: bool,
    /// 是否为未跟踪文件（`??`）。
    pub untracked: bool,
}

/// 校验单个相对路径可安全传给 `git checkout -- <path>`（禁绝对路径、禁 `..`、禁控制字符、禁 `-` 前缀）。
fn safe_restore_path(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.chars().any(char::is_control)
        && !raw.starts_with(['/', '\\'])
        && !raw.contains(['\\', ':'])
        && raw.split('/').all(|seg| {
            !seg.is_empty() && seg != "." && seg != ".." && !seg.eq_ignore_ascii_case(".git")
        })
}

/// 解析 `git status --porcelain=v1 -z -uall` 输出（正确处理 `R`/`C` 双路径记录）。
fn parse_porcelain_z(bytes: &[u8]) -> Vec<DirtyEntry> {
    let mut out = Vec::new();
    let mut parts = bytes.split(|b| *b == 0);
    while let Some(rec) = parts.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let path_bytes = &rec[3..];
        let path = String::from_utf8_lossy(path_bytes).replace('\\', "/");
        if matches!(x, b'R' | b'C') {
            // `-z` 模式下重命名/复制后紧跟原路径记录，消费掉以防错位解析。
            let _ = parts.next();
        }
        let untracked = x == b'?' && y == b'?';
        let ignored = x == b'!' && y == b'!';
        if ignored {
            continue;
        }
        let staged = !untracked && x != b' ';
        let unstaged = !untracked && y != b' ';
        out.push(DirtyEntry {
            path,
            staged,
            unstaged,
            untracked,
        });
    }
    out
}

/// 枚举指定工作区目录的当前脏文件明细（精确区分暂存、未暂存与未跟踪）。
pub fn list_dirty_entries(dir: &Path) -> io::Result<Vec<DirtyEntry>> {
    let out = cicd_git_ro(dir, &["status", "--porcelain=v1", "-z", "-uall"]).output()?;
    if !out.status.success() {
        return Err(git_err("枚举工作区变更失败", &out));
    }
    Ok(parse_porcelain_z(&out.stdout))
}

/// 精准还原指定的已跟踪相对路径的工作区改动（每批最多 64 个路径，不触碰其他文件）。
pub fn restore_tracked_paths(dir: &Path, paths: &[String]) -> io::Result<usize> {
    let mut clean: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in paths {
        let norm = raw.trim().replace('\\', "/");
        let norm = norm.trim_start_matches("./").to_owned();
        if !safe_restore_path(&norm) {
            return Err(io::Error::other(format!("拒绝还原不安全路径 · {raw}")));
        }
        if seen.insert(norm.clone()) {
            clean.push(norm);
        }
    }
    if clean.is_empty() {
        return Ok(0);
    }
    for chunk in clean.chunks(64) {
        let mut args: Vec<&str> = Vec::with_capacity(chunk.len() + 2);
        args.push("checkout");
        args.push("--");
        for p in chunk {
            args.push(p.as_str());
        }
        let out = cicd_git(dir, &args).output()?;
        if !out.status.success() {
            return Err(git_err("还原生成文件失败", &out));
        }
    }
    Ok(clean.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// 供单元测试使用的回环 HTTP Git CGI 服务（仅绑定 `127.0.0.1:0`，`Drop` 时自动停止）。
    struct LoopbackGitHttp {
        port: u16,
        stop: Arc<AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl LoopbackGitHttp {
        fn start(project_root: &Path) -> io::Result<Self> {
            use std::io::{BufRead, BufReader, Read, Write};
            use std::net::TcpListener;
            let exec_out = Command::new("git").arg("--exec-path").output()?;
            let backend = PathBuf::from(String::from_utf8_lossy(&exec_out.stdout).trim())
                .join("git-http-backend");
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let port = listener.local_addr()?.port();
            let root = project_root.to_path_buf();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let join = std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let mut stream = stream;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let mut reader = BufReader::new(match stream.try_clone() {
                        Ok(s) => s,
                        Err(_) => continue,
                    });
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_owned();
                    let target = parts.next().unwrap_or("/").to_owned();
                    let (path_info, query) =
                        target.split_once('?').unwrap_or((target.as_str(), ""));
                    let mut content_len: usize = 0;
                    let mut content_type = String::new();
                    let mut chunked = false;
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':') {
                            let kl = k.trim().to_ascii_lowercase();
                            let vv = v.trim();
                            match kl.as_str() {
                                "content-length" => content_len = vv.parse().unwrap_or(0),
                                "content-type" => content_type = vv.to_owned(),
                                "transfer-encoding" => {
                                    chunked = vv.to_ascii_lowercase().contains("chunked")
                                }
                                _ => {}
                            }
                        }
                    }
                    let mut body = Vec::new();
                    if chunked {
                        loop {
                            let mut sz_line = String::new();
                            if reader.read_line(&mut sz_line).unwrap_or(0) == 0 {
                                break;
                            }
                            let sz = usize::from_str_radix(
                                sz_line.trim().split(';').next().unwrap_or("0"),
                                16,
                            )
                            .unwrap_or(0);
                            if sz == 0 {
                                break;
                            }
                            let mut buf = vec![0u8; sz];
                            if reader.read_exact(&mut buf).is_err() {
                                break;
                            }
                            body.extend_from_slice(&buf);
                            let mut crlf = [0u8; 2];
                            let _ = reader.read_exact(&mut crlf);
                        }
                    } else if content_len > 0 {
                        body.resize(content_len, 0);
                        let _ = reader.read_exact(&mut body);
                    }
                    let mut cmd = Command::new(&backend);
                    cmd.env("GIT_PROJECT_ROOT", &root)
                        .env("GIT_HTTP_EXPORT_ALL", "1")
                        .env("REQUEST_METHOD", &method)
                        .env("PATH_INFO", path_info)
                        .env("QUERY_STRING", query)
                        .env("CONTENT_TYPE", &content_type)
                        .env("CONTENT_LENGTH", body.len().to_string())
                        .env("REMOTE_USER", "tester")
                        .env("REMOTE_ADDR", "127.0.0.1")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    let Ok(mut child) = cmd.spawn() else { continue };
                    if let Some(mut sin) = child.stdin.take() {
                        let _ = sin.write_all(&body);
                    }
                    let Ok(out) = child.wait_with_output() else {
                        continue;
                    };
                    let sep = out
                        .stdout
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|i| (i, 4))
                        .or_else(|| {
                            out.stdout
                                .windows(2)
                                .position(|w| w == b"\n\n")
                                .map(|i| (i, 2))
                        });
                    let (hdr_bytes, resp_body) = match sep {
                        Some((i, d)) => (&out.stdout[..i], &out.stdout[i + d..]),
                        None => (&b""[..], &out.stdout[..]),
                    };
                    let mut status = "200 OK".to_owned();
                    let mut out_hdrs = Vec::new();
                    for line in String::from_utf8_lossy(hdr_bytes).lines() {
                        let trimmed = line.trim();
                        if let Some(st) = trimmed
                            .strip_prefix("Status:")
                            .or_else(|| trimmed.strip_prefix("status:"))
                        {
                            status = st.trim().to_owned();
                        } else if !trimmed.is_empty() {
                            out_hdrs.push(trimmed.to_owned());
                        }
                    }
                    let _ = write!(stream, "HTTP/1.1 {status}\r\n");
                    for h in out_hdrs {
                        let _ = write!(stream, "{h}\r\n");
                    }
                    let _ = write!(
                        stream,
                        "Content-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp_body);
                    let _ = stream.flush();
                }
            });
            Ok(Self {
                port,
                stop,
                join: Some(join),
            })
        }

        fn url(&self, repo_name: &str) -> String {
            format!("http://127.0.0.1:{}/{repo_name}", self.port)
        }
    }

    impl Drop for LoopbackGitHttp {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
            if let Some(h) = self.join.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn parses_commit_log_and_cherry_output() -> io::Result<()> {
        let oid_a = "a".repeat(40);
        let oid_b = "b".repeat(40);
        let oid_c = "c".repeat(40);
        let raw = format!(
            "{oid_b}\0{oid_a}\0Alice\02026-12-20T10:00:00+08:00\0feat: 中文 提交\0\
             {oid_a}\0\0Bob\02026-12-19T09:00:00+08:00\0init\0"
        );
        let parsed = parse_commit_log(raw.as_bytes())?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].oid, oid_b);
        assert_eq!(parsed[0].short_oid, "bbbbbbbb");
        assert_eq!(parsed[0].parents, vec![oid_a.clone()]);
        assert_eq!(parsed[0].subject, "feat: 中文 提交");
        assert!(parsed[1].parents.is_empty());

        let cherry_raw = format!("- {oid_a}\n+ {oid_c}\n");
        let (matched, unmatched) = parse_cherry_output(cherry_raw.as_bytes());
        assert!(matched.contains(&oid_a));
        assert!(unmatched.contains(&oid_c));
        assert!(!matched.contains(&oid_c));
        Ok(())
    }

    #[test]
    fn validates_remote_and_oid_guards() {
        assert!(is_valid_remote_name("origin"));
        assert!(!is_valid_remote_name("-evil"));
        assert!(!is_valid_remote_name("a/b"));
        assert!(!is_valid_remote_name(""));
        assert!(is_valid_oid(&"0".repeat(40)));
        assert!(is_valid_oid(&"f".repeat(64)));
        assert!(!is_valid_oid("abc1234"));
        assert!(is_valid_rev("refs/remotes/origin/main"));
        assert!(is_valid_rev("refs/heads/release/2026"));
        assert!(!is_valid_rev("HEAD~1"));
    }

    #[test]
    fn pull_primary_checkout_handles_ff_up_to_date_dirty_and_diverged() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gitspace-primary-pull-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root)?;
        let res = (|| -> io::Result<()> {
            let run_git = |dir: &Path, args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(dir)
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
            let bare = root.join("origin.git");
            std::fs::create_dir_all(&bare)?;
            run_git(&bare, &["init", "--bare", "-b", "main"])?;
            run_git(&bare, &["config", "http.receivepack", "true"])?;
            let srv = LoopbackGitHttp::start(&root)?;
            let remote_url = srv.url("origin.git");
            run_git(&root, &["clone", &remote_url, "dev"])?;
            run_git(&root, &["clone", &remote_url, "other"])?;
            let dev = root.join("dev");
            let other = root.join("other");
            run_git(&dev, &["checkout", "-B", "main"])?;
            run_git(&other, &["checkout", "-B", "main"])?;

            std::fs::write(dev.join("f.txt"), "v1\n")?;
            run_git(&dev, &["add", "f.txt"])?;
            run_git(&dev, &["commit", "-m", "v1"])?;
            run_git(&dev, &["push", "-u", "origin", "main"])?;
            run_git(&other, &["pull", "origin", "main"])?;

            // 0. 安全拦截：file:// 与本地裸仓路径以及受限 config 均被拒绝
            run_git(
                &dev,
                &[
                    "remote",
                    "add",
                    "evil-file",
                    &format!("file://{}", bare.display()),
                ],
            )?;
            assert!(
                pull_primary_checkout(&dev, "evil-file").is_err()
                    || check_cicd_remote_safety(&dev, "evil-file", false).is_err()
            );
            run_git(&dev, &["remote", "remove", "evil-file"])?;
            run_git(
                &dev,
                &["remote", "add", "evil-bare", &bare.display().to_string()],
            )?;
            assert!(check_cicd_remote_safety(&dev, "evil-bare", false).is_err());
            run_git(&dev, &["remote", "remove", "evil-bare"])?;
            run_git(&dev, &["config", "--local", "core.sshCommand", "echo pwn"])?;
            assert!(pull_primary_checkout(&dev, "origin").is_err());
            run_git(&dev, &["config", "--local", "--unset", "core.sshCommand"])?;
            run_git(&dev, &["config", "--local", "credential.helper", "!sh"])?;
            assert!(pull_primary_checkout(&dev, "origin").is_err());
            run_git(&dev, &["config", "--local", "--unset", "credential.helper"])?;

            // 1. 已是最新
            let same = pull_primary_checkout(&dev, "origin")?;
            assert!(!same.updated);
            assert_eq!(same.before_oid, same.after_oid);

            // 2. 远端推进后快进拉取成功
            std::fs::write(other.join("f.txt"), "v2\n")?;
            run_git(&other, &["add", "f.txt"])?;
            run_git(&other, &["commit", "-m", "v2"])?;
            run_git(&other, &["push", "origin", "main"])?;
            let ff = pull_primary_checkout(&dev, "origin")?;
            assert!(ff.updated);
            assert_eq!(std::fs::read_to_string(dev.join("f.txt"))?, "v2\n");

            // 3. 脏工作区默认拒绝拉取；允许丢弃时自动重置跟踪变更、保留忽略文件并快进拉取
            std::fs::write(dev.join(".gitignore"), "ignored.log\n")?;
            run_git(&dev, &["add", ".gitignore"])?;
            run_git(&dev, &["commit", "-m", "gitignore"])?;
            run_git(&dev, &["push", "origin", "main"])?;
            run_git(&other, &["pull", "origin", "main"])?;
            std::fs::write(other.join("f.txt"), "v3\n")?;
            run_git(&other, &["add", "f.txt"])?;
            run_git(&other, &["commit", "-m", "v3"])?;
            run_git(&other, &["push", "origin", "main"])?;

            std::fs::write(dev.join("f.txt"), "dirty\n")?;
            std::fs::write(dev.join("untracked.tmp"), "tmp\n")?;
            std::fs::write(dev.join("ignored.log"), "keep\n")?;
            let dirty_err = pull_primary_checkout(&dev, "origin")
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(dirty_err.contains("未提交变更"));
            assert!(dev.join("untracked.tmp").exists());
            assert!(dev.join("ignored.log").exists());

            let discarded_ff = pull_primary_checkout_with_options(&dev, "origin", true, None)?;
            assert!(discarded_ff.discarded_dirty);
            assert!(discarded_ff.updated);
            assert_eq!(std::fs::read_to_string(dev.join("f.txt"))?, "v3\n");
            assert!(!dev.join("untracked.tmp").exists());
            assert!(dev.join("ignored.log").exists());

            // 预取消标志应立即返回 Interrupted
            let cancel_flag = AtomicBool::new(true);
            let cancelled =
                pull_primary_checkout_with_options(&dev, "origin", false, Some(&cancel_flag));
            assert_eq!(
                cancelled.err().map(|e| e.kind()),
                Some(io::ErrorKind::Interrupted)
            );

            // 4. 仅本地领先（未分叉）应报告 ahead_count 且不改写提交
            std::fs::write(dev.join("local.txt"), "local\n")?;
            run_git(&dev, &["add", "local.txt"])?;
            run_git(&dev, &["commit", "-m", "local"])?;
            let ahead_only = pull_primary_checkout(&dev, "origin")?;
            assert!(!ahead_only.updated);
            assert_eq!(ahead_only.ahead_count, 1);

            // 5. 分叉拒绝快进拉取
            std::fs::write(other.join("remote.txt"), "remote\n")?;
            run_git(&other, &["add", "remote.txt"])?;
            run_git(&other, &["commit", "-m", "remote"])?;
            run_git(&other, &["push", "origin", "main"])?;
            let div_err = pull_primary_checkout(&dev, "origin")
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(div_err.contains("已分叉"));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        res
    }

    #[test]
    fn delete_temp_branch_safe_and_commit_push_single_file() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gitspace-cicd-helpers-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root)?;
        let res = (|| -> io::Result<()> {
            let run_git = |dir: &Path, args: &[&str]| -> io::Result<String> {
                let out = Command::new("git")
                    .current_dir(dir)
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
            let bare = root.join("origin.git");
            std::fs::create_dir_all(&bare)?;
            run_git(&bare, &["init", "--bare", "-b", "main"])?;
            run_git(&bare, &["config", "http.receivepack", "true"])?;
            let srv = LoopbackGitHttp::start(&root)?;
            run_git(&root, &["clone", &srv.url("origin.git"), "work"])?;
            let work = root.join("work");
            run_git(&work, &["checkout", "-B", "main"])?;
            run_git(&work, &["config", "user.name", "t"])?;
            run_git(&work, &["config", "user.email", "t@example.invalid"])?;
            std::fs::write(work.join("version.json"), "{\"v\":\"1.0.0\"}\n")?;
            run_git(&work, &["add", "version.json"])?;
            run_git(&work, &["commit", "-m", "init"])?;
            run_git(&work, &["push", "-u", "origin", "main"])?;

            // 1. 当前位于 main 时删除其他临时分支，绝不得 detach 主仓 HEAD
            run_git(&work, &["branch", "release/tmp"])?;
            delete_temp_release_branch_safe(&work, "release/tmp")?;
            let (cur, _, _) = crate::head_status(&work)?;
            assert_eq!(cur, "main");
            assert!(run_git(&work, &["show-ref", "--verify", "refs/heads/release/tmp"]).is_err());

            // 2. 当前正好检出临时分支时，先 detach 再删除
            run_git(&work, &["checkout", "-b", "release/tmp2"])?;
            delete_temp_release_branch_safe(&work, "release/tmp2")?;
            assert!(run_git(&work, &["show-ref", "--verify", "refs/heads/release/tmp2"]).is_err());
            run_git(&work, &["checkout", "main"])?;

            // 3. 单文件提交推送并拦截非法远端/路径穿越
            std::fs::write(work.join("version.json"), "{\"v\":\"1.0.1\"}\n")?;
            assert!(
                commit_and_push_single_file(&work, "../evil.json", "bump", "origin", "main", None,)
                    .is_err()
            );
            assert!(
                commit_and_push_single_file(&work, "version.json", "bump", "-evil", "main", None,)
                    .is_err()
            );
            commit_and_push_single_file(
                &work,
                "version.json",
                "chore: bump to 1.0.1",
                "origin",
                "main",
                None,
            )?;
            let remote_show = run_git(&bare, &["show", "main:version.json"])?;
            assert!(remote_show.contains("1.0.1"));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        res
    }

    #[test]
    fn list_dirty_entries_and_restore_tracked_paths_only_touches_targets() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gitspace-cicd-restore-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("src"))?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<()> {
                let out = Command::new("git")
                    .current_dir(&root)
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
            std::fs::write(root.join("src/auto-imports.d.ts"), "// orig\n")?;
            std::fs::write(root.join("src/app.ts"), "export const v = 1;\n")?;
            run_git(&["add", "."])?;
            run_git(&["commit", "-m", "init"])?;

            std::fs::write(root.join("src/auto-imports.d.ts"), "// gen-dirty\n")?;
            std::fs::write(root.join("src/app.ts"), "export const v = 2;\n")?;
            std::fs::write(root.join("scratch.txt"), "keep-me\n")?;

            let entries = list_dirty_entries(&root)?;
            assert_eq!(entries.len(), 3);
            let restored = restore_tracked_paths(&root, &["src/auto-imports.d.ts".to_owned()])?;
            assert_eq!(restored, 1);

            assert_eq!(
                std::fs::read_to_string(root.join("src/auto-imports.d.ts"))?,
                "// orig\n"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("src/app.ts"))?,
                "export const v = 2;\n"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("scratch.txt"))?,
                "keep-me\n"
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        res
    }
}
