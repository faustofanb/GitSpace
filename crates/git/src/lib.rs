//! 系统 Git 只读适配器。每次调用固定目标目录，禁止向父仓回溯。

pub mod actions;
pub mod cancel;
pub mod checkpoints;
pub mod cicd;
pub mod delivery;
pub mod history;
pub mod review;
pub mod trees;
pub use cancel::CancelToken;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gitspace_domain::{Head, Occupancy};

/// 只读 Git 子进程默认超时时长（15 秒）。
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// 本地写 Git 子进程默认超时时长（60 秒）。
pub const LOCAL_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// 远端网络 Git 子进程默认超时时长（120 秒）。
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
/// 单个只读查询或错误流默认采集字节上限（16 MiB）。
const DEFAULT_MAX_OUTPUT: u64 = 16 * 1024 * 1024;

/// 通过独立仓读取的本地事实，无需访问远端或执行项目脚本。
pub struct GitSnapshot {
    /// 由 Git 报告的公共目录，交给文件适配器验证并规范化。
    pub common_dir: PathBuf,
    /// 主检出位置。
    pub main: PathBuf,
    /// 主检出的分支或游离对象。
    pub head: Head,
    /// 首次提交前为空。
    pub oid: Option<String>,
    /// 远端配置名，不含 URL。
    pub remotes: Vec<String>,
    /// 其余注册项只作占用展示。
    pub occupied: Vec<Occupancy>,
}

/// 轻量工作树列表快照（单次 `git worktree list --porcelain -z` 采集，空仓按需回退读 `HEAD`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeListSnapshot {
    /// 主检出位置。
    pub main: PathBuf,
    /// 主检出的分支或游离对象。
    pub head: Head,
    /// 其余注册项只作占用展示。
    pub occupied: Vec<Occupancy>,
}

/// 单子进程读取主检出及关联工作树列表，支持协作式取消；仅在记录缺失 `HEAD` 时回退读取。
pub fn list_worktrees_cancellable(
    root: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<WorktreeListSnapshot> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let trees = query_cancellable(root, &["worktree", "list", "--porcelain", "-z"], cancel)?;
    if !trees.status.success() {
        return Err(io::Error::other(
            "无法列出 Git 工作树，请核对本机 Git 版本和访问权限",
        ));
    }
    let mut registrations = parse_worktrees(&trees.stdout)?;
    let root_canon = root.canonicalize().ok();
    let selected = registrations
        .iter()
        .position(|(t, _)| {
            t.path == root || (root_canon.is_some() && t.path.canonicalize().ok() == root_canon)
        })
        .ok_or_else(|| io::Error::other("检出位置不在 Git 注册内"))?;
    if selected != 0 {
        return Err(io::Error::other("非主检出位置"));
    }
    let (primary, _) = registrations.remove(selected);
    let head = match primary.head {
        Some(h) => h,
        None => read_head_cancellable(root, cancel)?,
    };
    Ok(WorktreeListSnapshot {
        main: primary.path,
        head,
        occupied: registrations.into_iter().map(|(tree, _)| tree).collect(),
    })
}

/// 固定主检出位置后核对分支与注册，拒绝探测过程中发生的引用错位。
pub fn inspect(root: &Path) -> io::Result<GitSnapshot> {
    inspect_checkout(root, true)
}

/// 轻量读取任意检出目录（主仓或工作树）的 `(HEAD OID, 分支名)`，不扫描占用列表或远端。
pub fn inspect_checkout_brief(
    root: &Path,
) -> io::Result<(Option<gitspace_domain::history::Oid>, Option<String>)> {
    let mut cmd = command(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let head_out = run_child_captured(cmd, "rev-parse HEAD", 1024, READ_TIMEOUT, None, None)?;
    let oid = if head_out.status.success() {
        let s = String::from_utf8_lossy(&head_out.stdout);
        gitspace_domain::history::Oid::parse(s.trim())
    } else {
        None
    };
    cmd = command(root, &["symbolic-ref", "--quiet", "HEAD"]);
    let sym_out = run_child_captured(cmd, "symbolic-ref HEAD", 1024, READ_TIMEOUT, None, None)?;
    let branch = match sym_out.status.code() {
        Some(0) => match parse_branch(&sym_out.stdout)? {
            Head::Branch(name) => Some(name),
            Head::Detached(_) => None,
        },
        _ => None,
    };
    Ok((oid, branch))
}

/// 核验已注册工作树的公共目录与独立控制目录，用于安全只读打开关联工作树。
pub fn inspect_linked(root: &Path) -> io::Result<(PathBuf, PathBuf)> {
    inspect_linked_cancellable(root, None)
}

/// 可协作取消的关联工作树探查（单次 `rev-parse` 完成公共目录、控制目录与仓顶核验）。
pub fn inspect_linked_cancellable(
    root: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<(PathBuf, PathBuf)> {
    let out = query_cancellable(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--git-dir",
            "--show-toplevel",
        ],
        cancel,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(
            "无法核对工作树公共目录与控制目录，请检查仓库权限",
        ));
    }
    let mut lines = out
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    let (Some(common_raw), Some(git_raw), Some(top_raw), None) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return Err(io::Error::other("Git 返回的工作树目录信息不完整"));
    };
    let common_dir = parse_path(common_raw)?;
    let git_dir = parse_path(git_raw)?;
    let toplevel = parse_path(top_raw)?;
    if toplevel.canonicalize()? != root.canonicalize()? {
        return Err(io::Error::other("目标目录不是仓库或工作树根目录"));
    }
    Ok((common_dir, git_dir))
}

/// 已有可信绑定时才允许选择同一 common dir 下的其他检出位置。
pub fn inspect_checkout(root: &Path, primary_only: bool) -> io::Result<GitSnapshot> {
    inspect_checkout_cancellable(root, primary_only, None)
}

/// 可协作取消的检出完整状态探查，拒绝探测过程中发生的引用错位。
pub fn inspect_checkout_cancellable(
    root: &Path,
    primary_only: bool,
    cancel: Option<&CancelToken>,
) -> io::Result<GitSnapshot> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let (common_res, head_res, trees_res, names_res) = std::thread::scope(|scope| {
        let common_t = scope.spawn(|| {
            query_cancellable(
                root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                cancel,
            )
        });
        let head_t = scope.spawn(|| read_head_cancellable(root, cancel));
        let trees_t = scope
            .spawn(|| query_cancellable(root, &["worktree", "list", "--porcelain", "-z"], cancel));
        let names_t = scope.spawn(|| {
            query_cancellable(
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
                cancel,
            )
        });
        (
            common_t
                .join()
                .map_err(|_| io::Error::other("读取 Git 公共目录线程异常终止"))
                .and_then(|r| r),
            head_t
                .join()
                .map_err(|_| io::Error::other("读取 HEAD 线程异常终止"))
                .and_then(|r| r),
            trees_t
                .join()
                .map_err(|_| io::Error::other("读取工作树列表线程异常终止"))
                .and_then(|r| r),
            names_t
                .join()
                .map_err(|_| io::Error::other("读取远端名称线程异常终止"))
                .and_then(|r| r),
        )
    });
    let common = common_res?;
    if !common.status.success() {
        return Err(io::Error::other("无法核对 Git 公共目录，请检查仓库权限"));
    }
    let common_dir = parse_path(common.stdout.strip_suffix(b"\n").unwrap_or(&common.stdout))?;
    let head = head_res?;
    let trees = trees_res?;
    if !trees.status.success() {
        return Err(io::Error::other(
            "无法列出 Git 工作树，请核对本机 Git 版本和访问权限",
        ));
    }
    let mut registrations = parse_worktrees(&trees.stdout)?;
    let root_canon = root.canonicalize().ok();
    let selected = registrations
        .iter()
        .position(|(t, _)| {
            t.path == root || (root_canon.is_some() && t.path.canonicalize().ok() == root_canon)
        })
        .ok_or_else(|| io::Error::other("检出位置不在 Git 注册内"))?;
    if primary_only && selected != 0 {
        return Err(io::Error::other("非主检出位置"));
    }
    let (primary, oid) = registrations.remove(selected);
    if primary.head.as_ref() != Some(&head) {
        return Err(io::Error::other("HEAD 与主检出注册不一致，请重新扫描"));
    }
    let names = names_res?;
    let remotes = match names.status.code() {
        Some(0) => remote_names(&names.stdout)?,
        Some(1) => vec![],
        _ => return Err(io::Error::other("无法读取仓库的本地远端名称")),
    };
    Ok(GitSnapshot {
        common_dir,
        main: primary.path,
        head,
        oid,
        remotes,
        occupied: registrations.into_iter().map(|(tree, _)| tree).collect(),
    })
}

/// 轻量复核读取期间 `common_dir`、`HEAD` 与提交对象未变化，避免重复执行完整 `inspect_checkout`。
pub(crate) fn verify_checkout_unchanged(
    root: &Path,
    before: &GitSnapshot,
    cancel: Option<&CancelToken>,
) -> io::Result<bool> {
    let check_head_sym = |sym: &str| -> bool {
        let is_detached = sym == "HEAD";
        match &before.head {
            Head::Branch(name) => {
                !is_detached && sym.strip_prefix("refs/heads/") == Some(name.as_str())
            }
            Head::Detached(_) => is_detached,
        }
    };
    if before.oid.is_some() {
        // 必须将 `HEAD^{commit}` 置于 `--symbolic-full-name` 之前，避免后者吞掉对象解析。
        let out = query_cancellable(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
                "HEAD^{commit}",
                "--symbolic-full-name",
                "HEAD",
            ],
            cancel,
        )?;
        if !out.status.success() {
            return Ok(false);
        }
        let mut lines = out
            .stdout
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
        let (Some(common_raw), Some(oid_raw), Some(sym_raw), None) =
            (lines.next(), lines.next(), lines.next(), lines.next())
        else {
            return Ok(false);
        };
        let Ok(common_dir) = parse_path(common_raw) else {
            return Ok(false);
        };
        let Ok(sym) = std::str::from_utf8(sym_raw) else {
            return Ok(false);
        };
        if common_dir != before.common_dir || !check_head_sym(sym) {
            return Ok(false);
        }
        let current_oid = parse_detached(oid_raw).ok().map(|h| match h {
            Head::Detached(v) => v,
            Head::Branch(v) => v,
        });
        return Ok(current_oid == before.oid);
    }
    // 未提交空仓下 `rev-parse --symbolic-full-name HEAD` 会退出 128，改用 `common_dir` + `read_head` + `HEAD^{commit}` 核验。
    let common_out = query_cancellable(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        cancel,
    )?;
    if !common_out.status.success() {
        return Ok(false);
    }
    let Ok(common_dir) = parse_path(
        common_out
            .stdout
            .strip_suffix(b"\n")
            .unwrap_or(&common_out.stdout),
    ) else {
        return Ok(false);
    };
    if common_dir != before.common_dir {
        return Ok(false);
    }
    let Ok(head) = read_head_cancellable(root, cancel) else {
        return Ok(false);
    };
    if head != before.head {
        return Ok(false);
    }
    let oid_out = query_cancellable(
        root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        cancel,
    )?;
    let current_oid = match oid_out.status.code() {
        Some(0) => Some(parse_detached(&oid_out.stdout)?).map(|h| match h {
            Head::Detached(v) => v,
            Head::Branch(v) => v,
        }),
        Some(1) => None,
        _ => return Ok(false),
    };
    Ok(current_oid == before.oid)
}

/// 从配置键提取名称。只接受 NUL 分隔的键，拒绝控制字符。
pub(crate) fn remote_names(bytes: &[u8]) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for raw in bytes.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        let name = std::str::from_utf8(raw)
            .ok()
            .and_then(|k| k.strip_prefix("remote."))
            .and_then(|k| k.strip_suffix(".url"))
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .ok_or_else(|| io::Error::other("远端名称无效"))?;
        names.push(name.to_owned());
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// Unix 保留换行和非 UTF-8 字节，其他平台对无法解码的路径明确报错。
fn decode_path(bytes: &[u8]) -> io::Result<PathBuf> {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(bytes).map_err(io::Error::other)?);
    Ok(path)
}

/// 工作树清单须给出绝对位置，不能依赖调用进程的当前目录。
fn parse_path(bytes: &[u8]) -> io::Result<PathBuf> {
    let path = decode_path(bytes)?;
    if !path.is_absolute() {
        return Err(io::Error::other("Git 未返回绝对路径"));
    }
    Ok(path)
}

/// 按 porcelain -z 逐字段读取，绝不按空格拆路径，也不保留锁定原因等私有文本。
fn parse_worktrees(bytes: &[u8]) -> io::Result<Vec<(Occupancy, Option<String>)>> {
    let mut result = Vec::new();
    let mut fields = bytes.split(|byte| *byte == 0);
    while let Some(first) = fields.next() {
        if first.is_empty() {
            continue;
        }
        let path = parse_path(
            first
                .strip_prefix(b"worktree ")
                .ok_or_else(|| io::Error::other("Git 工作树记录无路径"))?,
        )?;
        let mut tree = Occupancy {
            path,
            head: None,
            locked: false,
            prunable: false,
        };
        let mut oid = None;
        let mut detached = false;
        for field in fields.by_ref().take_while(|s| !s.is_empty()) {
            if let Some(raw) = field.strip_prefix(b"HEAD ") {
                if let Head::Detached(value) = parse_detached(raw)?
                    && !value.bytes().all(|b| b == b'0')
                {
                    oid = Some(value);
                }
            } else if let Some(branch) = field.strip_prefix(b"branch ") {
                tree.head = Some(parse_branch(branch)?);
            } else if field == b"detached" {
                detached = true;
            } else if field == b"locked" || field.starts_with(b"locked ") {
                tree.locked = true;
            } else if field == b"prunable" || field.starts_with(b"prunable ") {
                tree.prunable = true;
            } else if field == b"bare" {
                return Err(io::Error::other("裸仓不能用作检出目录"));
            }
        }
        if detached {
            if oid.is_none() {
                tree.prunable = true;
            }
            tree.head = oid.clone().map(Head::Detached);
        }
        result.push((tree, oid));
    }
    Ok(result)
}

/// 查询已确认存在 .git 目录的候选仓。未创建首个提交时也能取得符号引用。
pub fn read_head(root: &Path) -> io::Result<Head> {
    read_head_cancellable(root, None)
}

/// 可协作取消的 `HEAD` 读取（同时兼容未提交空仓与游离提交）。
pub fn read_head_cancellable(root: &Path, cancel: Option<&CancelToken>) -> io::Result<Head> {
    let symbolic = query_cancellable(root, &["symbolic-ref", "--quiet", "HEAD"], cancel)?;
    match symbolic.status.code() {
        Some(0) => parse_branch(&symbolic.stdout),
        Some(1) => {
            // symbolic-ref 的退出码 1 只表示非符号引用，仍需确认对象实际可达。
            let detached = query_cancellable(
                root,
                &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                cancel,
            )?;
            if !detached.status.success() {
                return Err(io::Error::other("无法核实游离 HEAD 对象"));
            }
            parse_detached(&detached.stdout)
        }
        _ => Err(io::Error::other("无法读取 HEAD，请核对仓库与访问权限")),
    }
}

/// 将路径列表中的绝对路径且不位于仓内的目录写入子进程 `PATH`（防仓内同名可执行文件劫持）。
pub(crate) fn apply_safe_path(cmd: &mut Command, root: &Path, extra_path: Option<&str>) {
    let Some(raw) = extra_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let safe = std::env::split_paths(raw)
        .filter(|dir| dir.is_absolute() && !dir.starts_with(root))
        .collect::<Vec<_>>();
    if let Ok(joined) = std::env::join_paths(safe)
        && !joined.is_empty()
    {
        cmd.env("PATH", joined);
    }
}

/// 将 Git 非零退出状态与脱敏输出格式化为可读、可操作的中文错误摘要。
pub(crate) fn format_git_failure(
    action: &str,
    status: std::process::ExitStatus,
    stderr: &[u8],
    stdout: &[u8],
) -> String {
    let detail = scrub_git_stderr(stderr, stdout);
    let exit_desc = if let Some(code) = status.code() {
        format!("退出码 {code}")
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                format!("被信号 {sig} 终止")
            } else {
                "异常终止".to_owned()
            }
        }
        #[cfg(not(unix))]
        {
            "异常终止".to_owned()
        }
    };
    let Some(msg) = detail else {
        return format!("{action}失败（{exit_desc}，无附加输出）");
    };
    let is_multiline = msg.contains('\n');
    let join_detail = |headline: &str| -> String {
        if is_multiline {
            format!("{headline}\n{msg}")
        } else {
            format!("{headline} · {msg}")
        }
    };
    let lower = msg.to_ascii_lowercase();
    if lower.contains("authentication failed")
        || lower.contains("permission denied (publickey)")
        || lower.contains("could not read username")
        || lower.contains("invalid username or token")
        || lower.contains("invalid username or password")
    {
        return join_detail(&format!(
            "{action}失败：远端认证未通过（请检查 SSH 密钥或 HTTPS 凭据）"
        ));
    }
    if lower.contains("could not resolve host")
        || lower.contains("failed to connect")
        || lower.contains("connection timed out")
        || lower.contains("connection refused")
        || lower.contains("unable to access")
    {
        return join_detail(&format!(
            "{action}失败：无法连接远端服务器（请检查网络、代理或远端地址）"
        ));
    }
    if lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("rejected")
    {
        return join_detail(&format!(
            "{action}失败：远端存在本地未包含的新提交，请先执行「拉取」合入后再推送"
        ));
    }
    if lower.contains("would be overwritten") {
        return join_detail(&format!(
            "{action}失败：本地未提交或未跟踪文件将被覆盖，请先处理本地改动"
        ));
    }
    if lower.contains("conflict")
        || lower.contains("automatic merge failed")
        || lower.contains("could not apply")
    {
        return join_detail(&format!(
            "{action}失败：发生代码冲突并已保留现场，请前往「工作区变更」解决冲突"
        ));
    }
    if lower.contains("index.lock")
        || (lower.contains("unable to create") && lower.contains(".lock"))
    {
        return join_detail(&format!(
            "{action}失败：仓库存在锁文件（index.lock），请确认没有其他 Git 进程在运行"
        ));
    }
    if lower.contains("hook declined")
        || lower.contains("lefthook")
        || lower.contains("pre-commit")
        || lower.contains("commit-msg")
        || lower.contains("pre-push")
        || lower.contains("husky")
        || lower.contains("lint-staged")
        || lower.contains("commitlint")
    {
        return if is_multiline {
            format!("{action}失败：仓库 Git 钩子校验未通过（{exit_desc}）\n{msg}")
        } else {
            format!("{action}失败：仓库 Git 钩子校验未通过 · {msg}")
        };
    }
    if is_multiline {
        format!("{action}失败（{exit_desc}）：\n{msg}")
    } else {
        format!("{action}失败（{exit_desc}）：{msg}")
    }
}

/// 完整清洗单路 Git 字节输出：规范换行、取 `\r` 刷新行的最后有效分段、去除 ANSI/控制符并脱敏 URL 凭据。
fn clean_git_stream(bytes: &[u8]) -> String {
    let decoded = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    let mut lines: Vec<String> = Vec::new();
    for raw_line in decoded.split('\n') {
        let resolved = if raw_line.contains('\r') {
            raw_line
                .split('\r')
                .map(|seg| {
                    gitspace_domain::strip_ansi_and_control(seg)
                        .trim_end()
                        .to_owned()
                })
                .rfind(|s| !s.trim().is_empty())
                .unwrap_or_default()
        } else {
            gitspace_domain::strip_ansi_and_control(raw_line)
                .trim_end()
                .to_owned()
        };
        lines.push(redact_url_credentials(&resolved));
    }
    let start = lines.iter().position(|l| !l.trim().is_empty());
    let end = lines.iter().rposition(|l| !l.trim().is_empty());
    match (start, end) {
        (Some(s), Some(e)) => lines[s..=e].join("\n"),
        _ => String::new(),
    }
}

/// 完整脱敏提取 Git 失败输出（同时保留 `stderr` 与 `stdout` 两路内容，不按行数或字节截断）。
pub(crate) fn scrub_git_stderr(stderr: &[u8], stdout: &[u8]) -> Option<String> {
    let err_text = clean_git_stream(stderr);
    let out_text = clean_git_stream(stdout);
    match (err_text.is_empty(), out_text.is_empty()) {
        (true, true) => None,
        (false, true) => Some(err_text),
        (true, false) => Some(out_text),
        (false, false) => {
            if err_text.contains(&out_text) {
                Some(err_text)
            } else if out_text.contains(&err_text) {
                Some(out_text)
            } else {
                Some(format!("{err_text}\n{out_text}"))
            }
        }
    }
}

/// 将字符串中的 `://user:pass@` 脱敏为 `://***@`。
fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let prefix_end = scheme_pos + 3;
        out.push_str(&rest[..prefix_end]);
        let after = &rest[prefix_end..];
        let seg_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\''))
            .unwrap_or(after.len());
        let authority = &after[..seg_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("***@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &after[seg_end..];
    }
    out.push_str(rest);
    out
}

/// 仅允许适配器内部的固定参数。忽略调用进程注入的仓库上下文，避免读取别的客户。
fn command(root: &Path, args: &[&str]) -> Command {
    let mut git = Command::new("git");
    // 不把 GUI 继承的仓库上下文或凭据传给 Git。排除相对搜索目录，不能误执行仓内同名文件。
    git.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        let safe =
            std::env::split_paths(&path).filter(|dir| dir.is_absolute() && !dir.starts_with(root));
        if let Ok(path) = std::env::join_paths(safe)
            && !path.is_empty()
        {
            git.env("PATH", path);
        }
    }
    git.current_dir(root)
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
            "--literal-pathspecs",
            "--no-optional-locks",
            "-c",
            "log.showSignature=false",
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
            "--git-dir=.git",
            "--work-tree=.",
        ])
        .args(args)
        .stdin(Stdio::null());
    git
}

/// 仅用于不接受用户 pathspec 的内置子命令（如 `git stash push` 与 `git check-ignore`）：
/// 仅移除子命令之前的全局 `--literal-pathspecs` 与对应环境变量，保留后续参数（如储藏说明原文）。
pub(crate) fn strip_literal_pathspecs(cmd: &Command) -> Command {
    let mut clean = Command::new(cmd.get_program());
    let mut past_subcommand = false;
    let mut expect_opt_value = false;
    for arg in cmd.get_args() {
        if !past_subcommand {
            if expect_opt_value {
                expect_opt_value = false;
                clean.arg(arg);
                continue;
            }
            if arg == std::ffi::OsStr::new("--literal-pathspecs") {
                continue;
            }
            let bytes = arg.as_encoded_bytes();
            if bytes == b"--" {
                past_subcommand = true;
            } else if matches!(
                bytes,
                b"-c" | b"-C" | b"--git-dir" | b"--work-tree" | b"--namespace"
            ) {
                expect_opt_value = true;
            } else if !bytes.starts_with(b"-") {
                past_subcommand = true;
            }
        }
        clean.arg(arg);
    }
    if let Some(dir) = cmd.get_current_dir() {
        clean.current_dir(dir);
    }
    clean.env_clear();
    for (k, v) in cmd.get_envs() {
        if k == std::ffi::OsStr::new("GIT_LITERAL_PATHSPECS") {
            continue;
        }
        if let Some(val) = v {
            clean.env(k, val);
        }
    }
    clean.stdin(Stdio::null());
    clean
}

/// 统一受控子进程采集入口：支持协作取消、超时中止、可选 `stdin` 独立线程写入（防 >64 KiB 管道死锁）与输出字节硬上限。
pub(crate) fn run_child_captured(
    mut cmd: Command,
    name: &str,
    max_stdout: u64,
    timeout: Duration,
    cancel: Option<&CancelToken>,
    stdin_bytes: Option<&[u8]>,
) -> io::Result<Output> {
    if let Some(token) = cancel {
        token.check()?;
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Git 缺少标准输出管道"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Git 缺少标准错误管道"))?;
    let stdin = if stdin_bytes.is_some() {
        child.stdin.take()
    } else {
        None
    };

    let holder: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
    if let Some(token) = cancel {
        token.register(&holder);
    }

    let stdin_handle = match (stdin, stdin_bytes) {
        (Some(mut pipe), Some(bytes)) => {
            let owned = bytes.to_vec();
            Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&owned);
                let _ = pipe.flush();
            }))
        }
        _ => None,
    };
    let eof = Arc::new((Mutex::new(false), Condvar::new()));
    let eof_writer = Arc::clone(&eof);
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .take(max_stdout.saturating_add(1))
            .read_to_end(&mut buf);
        if let Ok(mut done) = eof_writer.0.lock() {
            *done = true;
            eof_writer.1.notify_all();
        }
        res.map(|_| buf)
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.take(DEFAULT_MAX_OUTPUT).read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    let mut polls = 0u32;
    let kill_and_join = |holder: &Arc<Mutex<Option<Child>>>| {
        if let Some(mut c) = holder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            #[cfg(unix)]
            {
                let pid = c.id();
                if pid > 1 {
                    let _ = Command::new("/bin/kill")
                        .args(["-KILL", "--", &format!("-{pid}")])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    };
    let bounded_wait_eof = |eof_pair: &Arc<(Mutex<bool>, Condvar)>| {
        if let Ok(mut guard) = eof_pair.0.lock() {
            let deadline = Instant::now() + Duration::from_millis(400);
            while !*guard {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                match eof_pair.1.wait_timeout(guard, rem) {
                    Ok((g, _)) => guard = g,
                    Err(_) => {
                        break;
                    }
                }
            }
        }
    };
    let exit_status = loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            kill_and_join(&holder);
            bounded_wait_eof(&eof);
            drop(stdin_handle);
            drop(stdout_handle);
            drop(stderr_handle);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消查询"));
        }
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            kill_and_join(&holder);
            bounded_wait_eof(&eof);
            drop(stdin_handle);
            drop(stdout_handle);
            drop(stderr_handle);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "Git {name} 执行超时（超过 {} 秒），已中止子进程",
                    timeout.as_secs()
                ),
            ));
        }
        let polled = {
            let mut guard = holder
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_mut() {
                Some(child) => child.try_wait(),
                None => return Err(io::Error::other("Git 子进程句柄已释放")),
            }
        };
        match polled {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let remaining = timeout.saturating_sub(elapsed);
                let step_ms = if polls < 5 {
                    1
                } else if polls < 10 {
                    3
                } else {
                    10
                };
                let wait_dur = Duration::from_millis(step_ms).min(remaining);
                polls = polls.saturating_add(1);
                let guard = eof.0.lock().unwrap_or_else(|p| p.into_inner());
                if *guard {
                    drop(guard);
                    // stdout 已 EOF 仅待内核回收退出状态：先主动让出调度避免固定 1ms 睡眠拖慢串行调用。
                    if polls <= 3 {
                        std::thread::yield_now();
                    } else if polls <= 8 {
                        std::thread::sleep(Duration::from_micros(200).min(remaining));
                    } else {
                        std::thread::sleep(Duration::from_millis(2).min(remaining));
                    }
                } else {
                    let _ = eof.1.wait_timeout(guard, wait_dur);
                }
            }
            Err(e) => {
                kill_and_join(&holder);
                if let Some(h) = stdin_handle {
                    let _ = h.join();
                }
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(e);
            }
        }
    };

    // 显式释放 holder 内的子进程句柄，防止取消线程再次引用已回收 PID。
    let _ = holder
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();

    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let out_res = stdout_handle
        .join()
        .map_err(|_| io::Error::other("读取 Git 标准输出线程异常终止"))?;
    let err_buf = stderr_handle.join().unwrap_or_default();

    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消查询"));
    }
    let out_buf = out_res?;
    if out_buf.len() as u64 > max_stdout {
        return Err(io::Error::other(format!(
            "单次 Git 输出超过 {} MiB，请缩小查询范围",
            (max_stdout / (1024 * 1024)).max(1)
        )));
    }
    Ok(Output {
        status: exit_status,
        stdout: out_buf,
        stderr: err_buf,
    })
}

/// 可协作取消且带默认只读超时的单一进程查询入口。
pub(crate) fn query_cancellable(
    root: &Path,
    args: &[&str],
    cancel: Option<&CancelToken>,
) -> io::Result<Output> {
    let name = args.first().copied().unwrap_or("query");
    run_child_captured(
        command(root, args),
        name,
        DEFAULT_MAX_OUTPUT,
        READ_TIMEOUT,
        cancel,
        None,
    )
}

/// 单一进程入口。错误只显示操作说明，不透传可能含地址或私密配置的 stderr。
fn query(root: &Path, args: &[&str]) -> io::Result<Output> {
    query_cancellable(root, args, None)
}

/// 仅剥离 Git 的行尾，不损失有效的分支层级。
fn output_line(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes)
        .map(|line| line.trim_end_matches(['\r', '\n']))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Git 输出不是 UTF-8"))
}

/// 远端或标签引用不能作为本地分支展示。
fn parse_branch(bytes: &[u8]) -> io::Result<Head> {
    output_line(bytes)?
        .strip_prefix("refs/heads/")
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
        .map(|name| Head::Branch(name.to_owned()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "HEAD 未指向本地分支"))
}

/// 只接受 Git 输出的完整对象名，展示层自行决定缩写长度。
fn parse_detached(bytes: &[u8]) -> io::Result<Head> {
    let oid = output_line(bytes)?;
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "无效的 Git 对象名",
        ));
    }
    Ok(Head::Detached(oid.to_owned()))
}

/// 列出指定仓库的所有本地分支短名（排序去重，不包含远端与标签）。
pub fn local_branches(root: &Path) -> io::Result<Vec<String>> {
    local_branches_cancellable(root, None)
}

/// 可协作取消的本地分支列表读取（排序去重，不包含远端与标签）。
pub fn local_branches_cancellable(
    root: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<String>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let out = query_cancellable(
        root,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        cancel,
    )?;
    if !out.status.success() {
        return Err(io::Error::other("无法读取本地分支列表"));
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "本地分支列表不是有效 UTF-8"))?;
    let mut branches: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .collect();
    branches.sort();
    branches.dedup();
    Ok(branches)
}

/// 读取当前目录的分支/游离 HEAD、完整提交 OID 以及是否存在未提交变更。
pub fn head_status(root: &Path) -> io::Result<(String, Option<String>, bool)> {
    let head = read_head(root).ok();
    let oid_out = query(root, &["rev-parse", "--verify", "HEAD"])?;
    let oid = if oid_out.status.success() {
        let s = output_line(&oid_out.stdout)?;
        if matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(s.to_owned())
        } else {
            None
        }
    } else {
        None
    };
    let branch_label = match head {
        Some(Head::Branch(name)) => name,
        Some(Head::Detached(d)) => format!("游离 {}", &d[..d.len().min(8)]),
        None => oid
            .as_deref()
            .map(|d| format!("游离 {}", &d[..d.len().min(8)]))
            .unwrap_or_else(|| "未知引用".into()),
    };
    let status_out = query(root, &["status", "--porcelain", "--untracked-files=normal"])?;
    let dirty = if status_out.status.success() {
        !status_out.stdout.is_empty()
    } else {
        false
    };
    Ok((branch_label, oid, dirty))
}

/// 为隔离构建准备安全 Git 命令，复用 `command()` 环境隔离并禁用网络、钩子与交互提示。
fn worktree_cmd(repo_root: &Path, args: &[&str]) -> Command {
    command(repo_root, args)
}

/// 在指定临时目录为本地分支创建游离工作树，用于隔离打包构建而不切换用户工作树。
pub fn add_detached_worktree(
    repo_root: &Path,
    target_dir: &Path,
    branch: &str,
) -> io::Result<String> {
    if branch.is_empty() || branch.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "无效的本地分支名",
        ));
    }
    let full_ref = format!("refs/heads/{branch}");
    let oid_out = query(repo_root, &["rev-parse", "--verify", &full_ref])?;
    if !oid_out.status.success() {
        return Err(io::Error::other(format!("本地分支不存在 · {branch}")));
    }
    let oid = output_line(&oid_out.stdout)?.to_owned();
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("无法解析分支提交号"));
    }
    if let Some(parent) = target_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut cmd = worktree_cmd(repo_root, &["worktree", "add", "--detach", "--"]);
    cmd.arg(target_dir.as_os_str()).arg(&oid);
    let add_out = run_child_captured(
        cmd,
        "worktree add",
        DEFAULT_MAX_OUTPUT,
        NETWORK_TIMEOUT,
        None,
        None,
    )?;
    if !add_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "创建隔离构建工作树",
            add_out.status,
            &add_out.stderr,
            &add_out.stdout,
        )));
    }
    Ok(oid)
}

/// 移除由 CI/CD 自身创建的临时游离工作树，避免残留占用。
pub fn remove_detached_worktree(repo_root: &Path, target_dir: &Path) -> io::Result<()> {
    let mut cmd = worktree_cmd(repo_root, &["worktree", "remove", "--force", "--"]);
    cmd.arg(target_dir.as_os_str());
    let out = run_child_captured(
        cmd,
        "worktree remove",
        DEFAULT_MAX_OUTPUT,
        LOCAL_WRITE_TIMEOUT,
        None,
        None,
    )?;
    if !out.status.success() {
        if target_dir.exists() {
            let _ = std::fs::remove_dir_all(target_dir);
        }
        let _ = run_child_captured(
            worktree_cmd(repo_root, &["worktree", "prune"]),
            "worktree prune",
            DEFAULT_MAX_OUTPUT,
            LOCAL_WRITE_TIMEOUT,
            None,
            None,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 字段中的换行不能被切成另一条注册。外部、游离和缺失占用均保留。
    #[test]
    fn parses_external_and_missing_worktrees() -> io::Result<()> {
        let oid = "a".repeat(40);
        let bytes = format!(
            "worktree /客户/仓\0HEAD {oid}\0branch refs/heads/开发\0\0worktree /外部/旧 树\n分组\0HEAD {oid}\0detached\0locked 保留\0\0worktree /缺失\0branch refs/heads/x/y\0prunable offline\0\0"
        );
        let trees = parse_worktrees(bytes.as_bytes())?;
        assert_eq!(trees.len(), 3);
        assert_eq!(trees[0].0.head, Some(Head::Branch("开发".into())));
        assert_eq!(trees[1].0.path, Path::new("/外部/旧 树\n分组"));
        assert!(trees[1].0.locked && trees[2].0.prunable);
        assert_eq!(trees[1].0.head, Some(Head::Detached(oid)));
        assert_eq!(trees[2].0.head, Some(Head::Branch("x/y".into())));
        Ok(())
    }

    /// 初始分支尚无提交时，不能把全零当成已存在的提交。
    #[test]
    fn unborn_branch_and_remote_keys() -> io::Result<()> {
        let bytes = format!(
            "worktree /repo\0HEAD {}\0branch refs/heads/first\0\0",
            "0".repeat(40)
        );
        assert!(parse_worktrees(bytes.as_bytes())?[0].1.is_none());
        assert_eq!(remote_names(b"remote.a.b.url\0remote.a.b.url\0")?, ["a.b"]);
        assert!(parse_worktrees(b"worktree /repo\0bare\0\0").is_err());
        Ok(())
    }

    /// 检查进程的只读参数和禁用懒获取设置，不启动真实 Git。
    #[test]
    fn disables_external_effects() {
        let command = command(Path::new("/local"), &["symbolic-ref", "--quiet", "HEAD"]);
        assert!(command.get_args().any(|s| s == "--no-optional-locks"));
        assert!(command.get_args().any(|s| s == "core.fsmonitor=false"));
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "GIT_NO_LAZY_FETCH" && v.is_some_and(|v| v == "1"))
        );
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "GIT_ALLOW_PROTOCOL" && v.is_some_and(|v| v.is_empty()))
        );
    }

    /// 中文、斜杠和换行须正确区分。
    #[test]
    fn preserves_nested_branch_names() -> io::Result<()> {
        assert_eq!(
            parse_branch("refs/heads/客户/分支\r\n".as_bytes())?,
            Head::Branch("客户/分支".into())
        );
        assert!(parse_branch(b"refs/tags/v1").is_err());
        assert!(parse_branch(b"refs/heads/").is_err());
        assert!(parse_branch(b"refs/heads/\xff").is_err());
        Ok(())
    }

    /// 同时支持两种 Git 对象名长度，缩写不能冒充完整身份。
    #[test]
    fn validates_detached_output() {
        for len in [40, 64] {
            assert!(parse_detached("a".repeat(len).as_bytes()).is_ok());
        }
        assert!(parse_detached(b"abc").is_err());
        assert!(parse_detached("x".repeat(40).as_bytes()).is_err());
    }

    #[test]
    fn scrubs_credentials_from_git_stderr() {
        let msg = scrub_git_stderr(
            b"fatal: unable to access 'https://user:s3cr3t@example.invalid/org/repo.git/': Failed\n",
            b"",
        );
        let text = msg.unwrap_or_default();
        assert!(!text.contains("s3cr3t"));
        assert!(text.contains("https://***@example.invalid/org/repo.git/"));
        assert!(scrub_git_stderr(b"   \n", b"").is_none());
    }

    #[test]
    fn scrub_git_stderr_preserves_all_hint_and_error_lines_with_newlines() {
        let raw = b"hint: Diverging branches can't be fast-forwarded, you need to either:\n\
                    hint:   git config pull.rebase false\n\
                    fatal: Need to specify how to reconcile divergent branches.\n\
                    error: failed to merge remote ref\n";
        let msg = scrub_git_stderr(raw, b"").unwrap_or_default();
        assert!(msg.contains("hint: Diverging branches"));
        assert!(msg.contains("hint:   git config pull.rebase false"));
        assert!(msg.contains("fatal: Need to specify"));
        assert!(msg.contains("error: failed to merge remote ref"));
        assert!(!msg.contains(" | "));

        let hints_only = b"hint: line one\nhint: line two\n";
        assert_eq!(
            scrub_git_stderr(hints_only, b"").as_deref(),
            Some("hint: line one\nhint: line two")
        );
    }

    #[test]
    fn format_git_failure_preserves_full_lefthook_stderr_and_stdout_without_truncation() {
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(1 << 8)
        };
        #[cfg(not(unix))]
        let status = match std::process::Command::new("sh")
            .args(["-c", "exit 1"])
            .status()
        {
            Ok(s) => s,
            Err(_) => return,
        };

        let stderr = "\
╭───────────────────────────────────────╮
│ 🥊 lefthook v1.13.6  hook: pre-commit │
╰───────────────────────────────────────╯
┃  lint ❯\x20
  syncing with https://bot:topsecret@example.invalid/org/repo.git
\rspinner...\r┃  typecheck ❯ failed (exit status 1)
";
        let stdout = "\
packages/app/src/views/index.vue
  124:9   error  'unusedVar' is assigned a value but never used  @typescript-eslint/no-unused-vars
  218:15  error  Property 'cancelReason' does not exist on type 'OrderItem'  ts(2339)

✖ 2 problems (2 errors, 0 warnings)
summary: (done in 4.21 seconds)
🥊  eslint (1.82 seconds)
🥊  vue-tsc (2.39 seconds)
";
        assert!(stderr.len() + stdout.len() > 240);
        let formatted =
            format_git_failure("Git 操作", status, stderr.as_bytes(), stdout.as_bytes());
        assert!(formatted.contains("仓库 Git 钩子校验未通过（退出码 1）\n"));
        assert!(!formatted.contains('…'));
        assert!(!formatted.contains("topsecret"));
        assert!(formatted.contains("https://***@example.invalid/org/repo.git"));
        assert!(formatted.contains("╭───────────────────────────────────────╮"));
        assert!(formatted.contains("lefthook v1.13.6  hook: pre-commit"));
        assert!(!formatted.contains("spinner..."));
        assert!(formatted.contains("┃  typecheck ❯ failed (exit status 1)"));
        assert!(formatted.contains("124:9   error  'unusedVar'"));
        assert!(formatted.contains("ts(2339)"));
        assert!(formatted.contains("vue-tsc (2.39 seconds)"));
    }

    #[test]
    fn format_git_failure_classifies_common_errors_and_strips_ansi() {
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(128 << 8)
        };
        #[cfg(not(unix))]
        let status = match std::process::Command::new("sh")
            .args(["-c", "exit 128"])
            .status()
        {
            Ok(s) => s,
            Err(_) => return,
        };

        let auth = format_git_failure(
            "拉取",
            status,
            b"\x1b[31mfatal: Authentication failed for 'https://u:pw@example.invalid/r.git/'\x1b[0m\n",
            b"",
        );
        assert!(auth.contains("远端认证未通过"));
        assert!(!auth.contains("pw@"));
        assert!(!auth.contains("\x1b["));

        let conflict = format_git_failure(
            "合并",
            status,
            b"CONFLICT (content): Merge conflict in src/app.rs\n",
            b"",
        );
        assert!(conflict.contains("发生代码冲突"));

        let rejected = format_git_failure(
            "推送",
            status,
            b"! [rejected] main -> main (non-fast-forward)\n",
            b"",
        );
        assert!(rejected.contains("远端存在本地未包含的新提交"));

        let lock = format_git_failure(
            "暂存",
            status,
            b"fatal: Unable to create '/tmp/r/.git/index.lock': File exists.\n",
            b"",
        );
        assert!(lock.contains("锁文件"));

        let empty = format_git_failure("操作", status, b"   \n", b"");
        assert_eq!(empty, "操作失败（退出码 128，无附加输出）");
        assert!(!empty.contains("exit status:"));
    }

    #[test]
    fn inspect_linked_cancellable_and_runner_timeout_cancel() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-runner-linked-{}-{nanos}",
            std::process::id()
        ));
        let repo = base.join("repo");
        let wt = base.join("wt");
        std::fs::create_dir_all(&repo)?;
        let res = (|| -> io::Result<()> {
            let run_git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
                let ok = Command::new("git")
                    .current_dir(cwd)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "Tester")
                    .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                    .env("GIT_COMMITTER_NAME", "Tester")
                    .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                    .status()?
                    .success();
                if !ok {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(())
            };
            run_git(&repo, &["init", "-b", "main"])?;
            let sub = repo.join("sub");
            std::fs::create_dir_all(&sub)?;
            std::fs::write(sub.join("a.txt"), "hi\n")?;
            run_git(&repo, &["add", "."])?;
            run_git(&repo, &["commit", "-m", "init"])?;
            run_git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "topic",
                    &wt.display().to_string(),
                    "main",
                ],
            )?;
            let repo_c = repo.canonicalize()?;
            let wt_c = wt.canonicalize()?;
            let (p_common, p_git) = inspect_linked_cancellable(&repo_c, None)?;
            assert_eq!(p_common.canonicalize()?, repo_c.join(".git"));
            assert_eq!(p_git.canonicalize()?, repo_c.join(".git"));
            let (w_common, w_git) = inspect_linked_cancellable(&wt_c, None)?;
            assert_eq!(w_common.canonicalize()?, repo_c.join(".git"));
            assert_ne!(w_git.canonicalize()?, repo_c.join(".git"));
            // 子目录必须被拒绝
            assert!(inspect_linked_cancellable(&sub.canonicalize()?, None).is_err());
            // 已取消令牌立即返回 Interrupted
            let cancelled = CancelToken::new();
            cancelled.cancel();
            assert_eq!(
                inspect_linked_cancellable(&repo_c, Some(&cancelled))
                    .err()
                    .map(|e| e.kind()),
                Some(io::ErrorKind::Interrupted)
            );
            // 超时中止返回 TimedOut
            #[cfg(unix)]
            {
                let mut sleep_cmd = Command::new("sleep");
                sleep_cmd.arg("2").stdin(Stdio::null());
                let err = run_child_captured(
                    sleep_cmd,
                    "sleep",
                    1024,
                    Duration::from_millis(50),
                    None,
                    None,
                )
                .err();
                assert_eq!(err.map(|e| e.kind()), Some(io::ErrorKind::TimedOut));
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn parse_worktrees_marks_unborn_detached_as_prunable() -> io::Result<()> {
        let raw = b"worktree /tmp/demo-main\0HEAD 0123456789abcdef0123456789abcdef01234567\0branch refs/heads/main\0\0\
worktree /tmp/demo-unborn\0HEAD 0000000000000000000000000000000000000000\0detached\0\0";
        let trees = parse_worktrees(raw)?;
        assert_eq!(trees.len(), 2);
        assert!(!trees[0].0.prunable);
        assert!(trees[1].0.prunable);
        assert!(trees[1].0.head.is_none());
        assert!(trees[1].1.is_none());
        Ok(())
    }

    #[test]
    fn strip_literal_pathspecs_keeps_subcommand_arguments() {
        let mut cmd = Command::new("git");
        cmd.args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "stash",
            "push",
            "-m",
            "--literal-pathspecs",
        ])
        .env("GIT_LITERAL_PATHSPECS", "1");
        let clean = strip_literal_pathspecs(&cmd);
        let args: Vec<_> = clean
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "--no-pager",
                "-c",
                "core.fsmonitor=false",
                "stash",
                "push",
                "-m",
                "--literal-pathspecs",
            ]
        );
        assert!(
            !clean
                .get_envs()
                .any(|(k, _)| k == std::ffi::OsStr::new("GIT_LITERAL_PATHSPECS"))
        );
    }

    #[test]
    fn verify_checkout_unchanged_handles_unborn_and_committed_repos() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-verify-unchanged-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let root = base.canonicalize()?;
            let run = |args: &[&str]| -> io::Result<()> {
                let ok = Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .status()?
                    .success();
                if !ok {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(())
            };
            run(&["init", "-b", "main"])?;
            let unborn = inspect_checkout_cancellable(&root, true, None)?;
            assert!(unborn.oid.is_none());
            assert!(verify_checkout_unchanged(&root, &unborn, None)?);
            assert_eq!(
                delivery::hooks_with_common(&root, &unborn.common_dir)?,
                unborn.common_dir.join("hooks")
            );
            assert_eq!(delivery::hooks(&root)?, unborn.common_dir.join("hooks"));

            std::fs::write(root.join("a.txt"), "hello\n")?;
            run(&["add", "."])?;
            run(&["commit", "-m", "init"])?;
            assert!(!verify_checkout_unchanged(&root, &unborn, None)?);
            let committed = inspect_checkout_cancellable(&root, true, None)?;
            assert!(committed.oid.is_some());
            assert!(verify_checkout_unchanged(&root, &committed, None)?);
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }

    #[test]
    fn list_worktrees_cancellable_matches_inspect_and_handles_edge_cases() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-list-worktrees-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let repo = base.join("repo");
            let wt = base.join("wt-feature");
            std::fs::create_dir_all(&repo)?;
            let root = repo.canonicalize()?;
            let run = |dir: &Path, args: &[&str]| -> io::Result<()> {
                let ok = Command::new("git")
                    .current_dir(dir)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .status()?
                    .success();
                if !ok {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(())
            };
            // 未提交空仓（0 commits）
            run(&root, &["init", "-b", "main"])?;
            let unborn_snap = list_worktrees_cancellable(&root, None)?;
            assert_eq!(unborn_snap.main, root);
            assert_eq!(unborn_snap.head, Head::Branch("main".into()));
            assert!(unborn_snap.occupied.is_empty());

            // 正常提交 + 关联工作树与 `inspect` 对齐
            std::fs::write(root.join("README.md"), "hello\n")?;
            run(&root, &["add", "README.md"])?;
            run(&root, &["commit", "-m", "init"])?;
            let wt_str = wt
                .to_str()
                .ok_or_else(|| io::Error::other("non-utf8 path"))?;
            run(&root, &["worktree", "add", "-b", "feat/demo", wt_str])?;
            let full = inspect(&root)?;
            let fast = list_worktrees_cancellable(&root, None)?;
            assert_eq!(fast.main, full.main);
            assert_eq!(fast.head, full.head);
            assert_eq!(fast.occupied, full.occupied);
            assert_eq!(
                local_branches_cancellable(&root, None)?,
                vec!["feat/demo".to_owned(), "main".to_owned()]
            );

            // 游离 HEAD
            run(&root, &["checkout", "--detach", "HEAD"])?;
            let detached_full = inspect(&root)?;
            let detached_fast = list_worktrees_cancellable(&root, None)?;
            assert_eq!(detached_fast.head, detached_full.head);
            assert!(matches!(detached_fast.head, Head::Detached(_)));

            // 取消令牌立即返回 Interrupted
            let cancelled = CancelToken::new();
            cancelled.cancel();
            assert_eq!(
                list_worktrees_cancellable(&root, Some(&cancelled))
                    .err()
                    .map(|e| e.kind()),
                Some(io::ErrorKind::Interrupted)
            );
            assert_eq!(
                local_branches_cancellable(&root, Some(&cancelled))
                    .err()
                    .map(|e| e.kind()),
                Some(io::ErrorKind::Interrupted)
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }
}
