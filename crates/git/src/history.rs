//! 本地 Git 浏览。只执行固定只读命令，不调用分页器、网络、仓库过滤器或外部差异驱动。

use super::{
    CancelToken, command, decode_path, inspect_checkout_cancellable, query,
    verify_checkout_unchanged,
};
use gitspace_domain::{CheckoutIdentity, history::*};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

/// 机器输出设置硬上限，超过时不解析半条记录。
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;

/// 不将 Git 的 stderr、远端地址或配置值直接带入 UI。
fn malformed() -> io::Error {
    io::Error::other("Git 输出不完整或格式不受支持，请刷新核对")
}

/// 逐文件路径以独立的原生参数传入。子进程输出有限，超限只停止本次查询。
pub(crate) fn run(
    root: &Path,
    args: &[&str],
    paths: &[&Path],
    no_index: bool,
) -> io::Result<Vec<u8>> {
    run_cancellable(root, args, paths, no_index, None)
}

/// 可协作取消的只读 Git 命令入口。仅应由查询链路传入取消令牌。
pub(crate) fn run_cancellable(
    root: &Path,
    args: &[&str],
    paths: &[&Path],
    no_index: bool,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<u8>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if paths.iter().any(|p| !work_path(p)) {
        return Err(io::Error::other("Git 文件路径越界"));
    }
    let mut cmd = command(root, args);
    cmd.args(paths);
    capture_cancellable(cmd, args.first().copied().unwrap_or(""), no_index, cancel)
}

/// 共用输出上限和错误脱敏，临时索引命令也不得产生无界输出。
pub(crate) fn capture(
    cmd: std::process::Command,
    name: &str,
    no_index: bool,
) -> io::Result<Vec<u8>> {
    capture_cancellable(cmd, name, no_index, None)
}

/// 可取消的子进程输出采集。复用统一执行内核以提供超时中止与僵尸进程回收。
pub(crate) fn capture_cancellable(
    cmd: std::process::Command,
    name: &str,
    no_index: bool,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<u8>> {
    let output =
        super::run_child_captured(cmd, name, MAX_OUTPUT, super::READ_TIMEOUT, cancel, None)?;
    if !(output.status.success() || no_index && output.status.code() == Some(1)) {
        return Err(io::Error::other(super::format_git_failure(
            &format!("Git {name} 查询"),
            output.status,
            &output.stderr,
            &[],
        )));
    }
    Ok(output.stdout)
}

/// 即使只读 status 也可能触发仓级 clean 或 process。未知过滤器不得自行执行。
pub(crate) fn check_filters(root: &Path) -> io::Result<()> {
    check_filters_cancellable(root, None)
}

/// 可协作取消的仓级内容过滤器检查。
pub(crate) fn check_filters_cancellable(
    root: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<()> {
    let config = super::query_cancellable(
        root,
        &[
            "config",
            "--includes",
            "--name-only",
            "--null",
            "--get-regexp",
            r"^filter\..*\.(clean|smudge|process)$",
        ],
        cancel,
    )?;
    match config.status.code() {
        Some(1) => Ok(()),
        Some(0) => Err(io::Error::other(
            "检测到仓级内容过滤器，未执行脚本，暂停工作区读取",
        )),
        _ => Err(io::Error::other("无法核对仓级过滤器")),
    }
}

/// 只接受完整的 NUL 记录。文件名可含换行。
fn records(data: &[u8]) -> io::Result<Vec<&[u8]>> {
    if data.is_empty() {
        return Ok(vec![]);
    }
    Ok(data
        .strip_suffix(&[0])
        .ok_or_else(malformed)?
        .split(|b| *b == 0)
        .collect())
}

/// Git 输出的引用或元数据必须能被无损表示。
fn text(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| malformed())
}
/// 对象名必须是完整哈希。
fn oid(bytes: &[u8]) -> io::Result<Oid> {
    Oid::parse(text(bytes)?).ok_or_else(malformed)
}
/// 以原始文件名查找，绝不按展示文字重新拼路径。
fn file(bytes: &[u8]) -> io::Result<PathBuf> {
    let path = decode_path(bytes)?;
    work_path(&path).then_some(path).ok_or_else(malformed)
}

/// 解析 porcelain v2 的两个独立区域以及 rename、unmerged 和 untracked 记录。
fn status(data: &[u8]) -> io::Result<Status> {
    let mut snapshot = Status::default();
    let mut rows = records(data)?.into_iter();
    while let Some(row) = rows.next() {
        if let Some(header) = row.strip_prefix(b"# ") {
            if let Some(value) = header.strip_prefix(b"branch.upstream ") {
                snapshot.upstream = Some(text(value)?.into())
            }
            if let Some(value) = header.strip_prefix(b"branch.ab ") {
                let (a, b) = text(value)?.split_once(' ').ok_or_else(malformed)?;
                if let (Some(a), Some(b)) = (a.strip_prefix('+'), b.strip_prefix('-'))
                    && a != "?"
                    && b != "?"
                {
                    snapshot.ahead_behind = Some((
                        a.parse().map_err(|_| malformed())?,
                        b.parse().map_err(|_| malformed())?,
                    ));
                }
            }
            continue;
        }
        if let Some(path) = row.strip_prefix(b"? ") {
            snapshot.changes.push(Change {
                side: Side::New,
                path: file(path)?,
                code: '?',
                previous: None,
            });
            continue;
        }
        let count = match row.first() {
            Some(b'1') => 9,
            Some(b'2') => 10,
            Some(b'u') => 11,
            _ => return Err(malformed()),
        };
        let fields = row.splitn(count, |b| *b == b' ').collect::<Vec<_>>();
        if fields.len() != count || fields[1].len() != 2 {
            return Err(malformed());
        }
        let path = file(fields[count - 1])?;
        if count == 11 {
            snapshot.changes.push(Change {
                side: Side::Conflict,
                path,
                code: 'U',
                previous: None,
            });
            continue;
        }
        let previous = if count == 10 {
            Some(file(rows.next().ok_or_else(malformed)?)?)
        } else {
            None
        };
        for (index, side) in [Side::Index, Side::Working].into_iter().enumerate() {
            let code = char::from(fields[1][index]);
            if code == '.' {
                continue;
            }
            if !"MADRCUT".contains(code) {
                return Err(malformed());
            }
            snapshot.changes.push(Change {
                side,
                path: path.clone(),
                code,
                previous: if matches!(code, 'R' | 'C') {
                    previous.clone()
                } else {
                    None
                },
            });
        }
    }
    Ok(snapshot)
}

/// 同时识别已在 Git 目录中启动但没有未合并文件的流程。
pub fn read_status(root: &Path, git_dir: &Path) -> io::Result<Status> {
    read_status_cancellable(root, git_dir, None)
}

/// 可协作取消的工作区状态查询，不在读取期间执行仓级内容过滤器。
pub(crate) fn read_status_cancellable(
    root: &Path,
    git_dir: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<Status> {
    if let Some(token) = cancel {
        token.check()?;
    }
    check_filters_cancellable(root, cancel)?;
    read_status_after_filter_check(root, git_dir, cancel)
}

/// 在调用方已完成 `check_filters` 后读取工作区状态，避免重复执行 `git config`。
pub(crate) fn read_status_after_filter_check(
    root: &Path,
    git_dir: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<Status> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let mut state = status(&run_cancellable(
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--ahead-behind",
            "--untracked-files=all",
            "--ignore-submodules=all",
            "--renames",
        ],
        &[],
        false,
        cancel,
    )?)?;
    state.operation_kind = active_operation_kind(git_dir)?;
    state.operation_detail = inspect_operation_detail(root, git_dir, &state.changes)?;
    state.operation = state
        .operation_kind
        .map(|k| k.label().to_owned())
        .or_else(|| {
            state
                .operation_detail
                .as_ref()
                .and_then(|d| d.lock.as_ref())
                .map(|_| "索引被锁定".to_owned())
        });
    Ok(state)
}

/// 识别 Git 目录中未结束的操作类型（不包含瞬时锁文件 `index.lock`）。
pub fn active_operation_kind(git_dir: &Path) -> io::Result<Option<GitOperationKind>> {
    for (file, kind) in [
        ("rebase-merge", GitOperationKind::Rebase),
        ("rebase-apply", GitOperationKind::RebaseApply),
        ("MERGE_HEAD", GitOperationKind::Merge),
        ("CHERRY_PICK_HEAD", GitOperationKind::CherryPick),
        ("REVERT_HEAD", GitOperationKind::Revert),
        ("sequencer", GitOperationKind::Sequencer),
        ("BISECT_START", GitOperationKind::Bisect),
    ] {
        if git_dir.join(file).try_exists()? {
            if file == "sequencer" {
                let has_state = git_dir.join("sequencer/todo").try_exists()?
                    || git_dir.join("sequencer/head").try_exists()?;
                if !has_state {
                    continue;
                }
            }
            return Ok(Some(kind));
        }
    }
    Ok(None)
}

/// 检查 Git 目录中是否存在未结束的进行中操作标记或索引锁（保留 `publish_index` 锁判定契约）。
pub fn active_operation(git_dir: &Path) -> io::Result<Option<String>> {
    if let Some(kind) = active_operation_kind(git_dir)? {
        return Ok(Some(kind.label().to_owned()));
    }
    if git_dir.join("index.lock").try_exists()? {
        return Ok(Some("索引被锁定".to_owned()));
    }
    Ok(None)
}

/// 只读检查常见 Git 锁文件是否存在，并结合修改时间与本机 `git` 进程判定活跃或疑似残留（绝不删除锁）。
pub fn detect_lock_info(root: &Path, git_dir: &Path) -> io::Result<Option<GitLockInfo>> {
    let mut found: Option<(String, u64)> = None;
    for name in [
        "index.lock",
        "HEAD.lock",
        "shallow.lock",
        "packed-refs.lock",
    ] {
        let p = git_dir.join(name);
        if p.try_exists()? {
            let age_secs = p
                .symlink_metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .map_or(0, |d| d.as_secs());
            found = Some((name.to_owned(), age_secs));
            break;
        }
    }
    let Some((file_name, age_secs)) = found else {
        return Ok(None);
    };
    let active_processes = find_active_git_processes(root, git_dir);
    let matched_repo = active_processes
        .iter()
        .any(|line| line.ends_with(" [当前仓库]"));
    let status = if age_secs < 10 || matched_repo || (!active_processes.is_empty() && age_secs < 60)
    {
        GitLockStatus::ActiveProcess
    } else {
        GitLockStatus::SuspectedStale
    };
    Ok(Some(GitLockInfo {
        file_name,
        age_secs,
        status,
        active_processes,
    }))
}

/// 判断字节前缀是否包含 NUL（用于快速跳过二进制文件的逐行 Blame 查询）。
fn looks_binary_prefix(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// 尽力采集当前运行中的 `git` 进程摘要（仅用于锁占用诊断，带 2 秒超时并通过 `lsof` 辅助匹配 cwd，失败时返回空列表）。
fn find_active_git_processes(root: &Path, git_dir: &Path) -> Vec<String> {
    #[cfg(unix)]
    {
        let mut ps_cmd = std::process::Command::new("/bin/ps");
        ps_cmd
            .args(["-eo", "pid=,comm=,args="])
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null());
        let Ok(out) = crate::run_child_captured(
            ps_cmd,
            "ps",
            2 * 1024 * 1024,
            std::time::Duration::from_secs(2),
            None,
            None,
        ) else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let self_pid = std::process::id().to_string();
        let root_s = root.to_string_lossy();
        let git_s = git_dir.to_string_lossy();
        let root_canon = root.canonicalize().ok();
        let git_canon = git_dir.canonicalize().ok();
        let mut items: Vec<(String, bool)> = Vec::new();
        let mut unmatched_pids: Vec<String> = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            let mut parts = trimmed.split_whitespace();
            let (Some(pid), Some(comm)) = (parts.next(), parts.next()) else {
                continue;
            };
            if pid == self_pid || !pid.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let base = comm.rsplit('/').next().unwrap_or(comm);
            if !base.eq_ignore_ascii_case("git") {
                continue;
            }
            // argv 可含访问凭证、远端 URL 和提交内容，绝不返回给桌面、记录或 MCP。
            let is_related = (!root_s.is_empty() && trimmed.contains(root_s.as_ref()))
                || (!git_s.is_empty() && trimmed.contains(git_s.as_ref()));
            if is_related {
                items.insert(0, (pid.to_owned(), true));
            } else if items.len() < 12 {
                unmatched_pids.push(pid.to_owned());
                items.push((pid.to_owned(), false));
            }
        }
        if !unmatched_pids.is_empty() {
            let pid_list = unmatched_pids.join(",");
            let mut lsof_cmd = std::process::Command::new("lsof");
            lsof_cmd
                .args(["-a", "-p", &pid_list, "-d", "cwd", "-Fn"])
                .env("LC_ALL", "C")
                .stdin(std::process::Stdio::null());
            if let Ok(lsof_out) = crate::run_child_captured(
                lsof_cmd,
                "lsof",
                512 * 1024,
                std::time::Duration::from_secs(2),
                None,
                None,
            ) && lsof_out.status.success()
            {
                let mut cur_pid: Option<String> = None;
                let mut matched_by_cwd = std::collections::BTreeSet::new();
                for l in String::from_utf8_lossy(&lsof_out.stdout).lines() {
                    if let Some(p) = l.strip_prefix('p') {
                        cur_pid = Some(p.trim().to_owned());
                    } else if let Some(cwd_raw) = l.strip_prefix('n')
                        && let Some(ref pid) = cur_pid
                    {
                        let cwd_p = Path::new(cwd_raw);
                        let cwd_canon = cwd_p.canonicalize().ok();
                        let hit = cwd_p.starts_with(root)
                            || cwd_p.starts_with(git_dir)
                            || cwd_canon.as_ref().is_some_and(|c| {
                                root_canon.as_ref().is_some_and(|r| c.starts_with(r))
                                    || git_canon.as_ref().is_some_and(|g| c.starts_with(g))
                            });
                        if hit {
                            matched_by_cwd.insert(pid.clone());
                        }
                    }
                }
                for (pid, rel) in &mut items {
                    if matched_by_cwd.contains(pid) {
                        *rel = true;
                    }
                }
            }
        }
        items.sort_by_key(|(_, rel)| !*rel);
        items
            .into_iter()
            .take(6)
            .map(|(pid, rel)| {
                if rel {
                    format!("PID {pid} · git [当前仓库]")
                } else {
                    format!("PID {pid} · git")
                }
            })
            .collect()
    }
    #[cfg(not(unix))]
    {
        let _ = (root, git_dir);
        Vec::new()
    }
}

/// 当单次操作在外部结束后，不能将同类型的下一次冲突误认成旧操作。
pub fn single_operation_source(git_dir: &Path, kind: GitOperationKind) -> Option<Oid> {
    let marker = match kind {
        GitOperationKind::CherryPick => "CHERRY_PICK_HEAD",
        GitOperationKind::Revert => "REVERT_HEAD",
        GitOperationKind::Merge => "MERGE_HEAD",
        _ => return None,
    };
    read_oid_file(&git_dir.join(marker))
}

/// 读取操作标记文件内的首个有效对象号。
fn read_oid_file(path: &Path) -> Option<Oid> {
    let raw = std::fs::read_to_string(path).ok()?;
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    Oid::parse(line)
}

/// 读取 `MERGE_MSG` 首行有效提交说明。
fn read_merge_msg_subject(git_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(git_dir.join("MERGE_MSG")).ok()?;
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    Some(line.chars().take(120).collect())
}

/// 查询指定提交的对象主题（失败时回退到 `MERGE_MSG`）。
fn read_source_subject(root: &Path, git_dir: &Path, oid: Option<&Oid>) -> Option<String> {
    if let Some(id) = oid
        && let Ok(out) = query(root, &["log", "-1", "--format=%s", id.as_str()])
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return Some(s.chars().take(120).collect());
        }
    }
    read_merge_msg_subject(git_dir)
}

/// 统计 `sequencer/todo` 中的有效待处理提交条目数量。
fn count_sequencer_todo_lines(git_dir: &Path) -> usize {
    std::fs::read_to_string(git_dir.join("sequencer/todo"))
        .ok()
        .map(|txt| {
            txt.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .count()
        })
        .unwrap_or(0)
}

/// 解析 `rebase-merge` / `rebase-apply` 的正整数步骤文件。
fn read_usize_file(path: &Path) -> Option<usize> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// 采集进行中 Git 操作与锁文件的只读结构化详情（无操作且无锁时返回 `Ok(None)`）。
pub fn inspect_operation_detail(
    root: &Path,
    git_dir: &Path,
    changes: &[Change],
) -> io::Result<Option<GitOperationDetail>> {
    let kind = active_operation_kind(git_dir)?;
    let lock = detect_lock_info(root, git_dir)?;
    if kind.is_none() && lock.is_none() {
        return Ok(None);
    }
    let mut source_oid: Option<Oid> = None;
    let mut source_subject: Option<String> = None;
    let mut remaining_steps = 0usize;
    let mut is_multi_step = false;

    if let Some(k) = kind {
        match k {
            GitOperationKind::CherryPick => {
                source_oid = single_operation_source(git_dir, k);
                source_subject = read_source_subject(root, git_dir, source_oid.as_ref());
                let todo = count_sequencer_todo_lines(git_dir);
                if todo > 0 {
                    remaining_steps = todo;
                    is_multi_step = true;
                }
            }
            GitOperationKind::Merge => {
                source_oid = single_operation_source(git_dir, k);
                source_subject = read_source_subject(root, git_dir, source_oid.as_ref());
            }
            GitOperationKind::Revert => {
                source_oid = single_operation_source(git_dir, k);
                source_subject = read_source_subject(root, git_dir, source_oid.as_ref());
                let todo = count_sequencer_todo_lines(git_dir);
                if todo > 0 {
                    remaining_steps = todo;
                    is_multi_step = true;
                }
            }
            GitOperationKind::Rebase => {
                source_oid = read_oid_file(&git_dir.join("rebase-merge/stopped-sha"))
                    .or_else(|| read_oid_file(&git_dir.join("REBASE_HEAD")));
                source_subject = read_source_subject(root, git_dir, source_oid.as_ref());
                let msgnum = read_usize_file(&git_dir.join("rebase-merge/msgnum")).unwrap_or(0);
                let end = read_usize_file(&git_dir.join("rebase-merge/end")).unwrap_or(0);
                if end > 0 {
                    remaining_steps = end.saturating_sub(msgnum);
                    is_multi_step = end > 1;
                }
            }
            GitOperationKind::RebaseApply => {
                source_oid = read_oid_file(&git_dir.join("REBASE_HEAD"));
                source_subject = read_source_subject(root, git_dir, source_oid.as_ref());
                let next = read_usize_file(&git_dir.join("rebase-apply/next")).unwrap_or(0);
                let last = read_usize_file(&git_dir.join("rebase-apply/last")).unwrap_or(0);
                if last > 0 {
                    remaining_steps = last.saturating_sub(next);
                    is_multi_step = last > 1;
                }
            }
            GitOperationKind::Sequencer => {
                source_oid = read_oid_file(&git_dir.join("sequencer/head"));
                source_subject = read_merge_msg_subject(git_dir);
                let todo = count_sequencer_todo_lines(git_dir);
                remaining_steps = todo.saturating_sub(1);
                is_multi_step = todo > 1;
            }
            GitOperationKind::Bisect => {}
        }
    }

    let mut has_staged_changes = changes.iter().any(|c| c.side == Side::Index);
    let has_conflicts = changes.iter().any(|c| c.side == Side::Conflict);
    if !has_staged_changes
        && !has_conflicts
        && lock.is_none()
        && matches!(
            kind,
            Some(
                GitOperationKind::CherryPick
                    | GitOperationKind::Revert
                    | GitOperationKind::Merge
                    | GitOperationKind::Rebase
                    | GitOperationKind::RebaseApply
                    | GitOperationKind::Sequencer
            )
        )
        && let Ok(out) = query(root, &["diff", "--cached", "--quiet"])
        && out.status.code() == Some(1)
    {
        has_staged_changes = true;
    }

    Ok(Some(GitOperationDetail {
        kind,
        source_oid,
        source_subject,
        has_staged_changes,
        remaining_steps,
        is_multi_step,
        lock,
        taken_over: false,
    }))
}

/// 解析 `%(upstream:track,nobracket)` 输出为 `(ahead_behind, upstream_gone)`。
fn parse_upstream_track(has_upstream: bool, track: &str) -> (Option<(u64, u64)>, bool) {
    if !has_upstream {
        return (None, false);
    }
    let trimmed = track.trim();
    if trimmed == "gone" {
        return (None, true);
    }
    if trimmed.is_empty() {
        return (Some((0, 0)), false);
    }
    let mut ahead = 0u64;
    let mut behind = 0u64;
    let mut recognized = false;
    for part in trimmed.split(',') {
        let seg = part.trim();
        if let Some(n) = seg
            .strip_prefix("ahead ")
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            ahead = n;
            recognized = true;
        } else if let Some(n) = seg
            .strip_prefix("behind ")
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            behind = n;
            recognized = true;
        }
    }
    if recognized {
        (Some((ahead, behind)), false)
    } else {
        (None, false)
    }
}

/// 引用自身及带注释标签的提交分别处理。符号引用只展示，不用于创建分支。
fn references(data: &[u8]) -> io::Result<Vec<Reference>> {
    let mut refs = vec![];
    for line in data.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let f = line.split(|b| *b == 0).collect::<Vec<_>>();
        let [
            name,
            object,
            kind,
            peeled,
            peeled_kind,
            upstream,
            sym,
            track,
        ] = f.as_slice()
        else {
            return Err(malformed());
        };
        let object = oid(object)?;
        let commit = if *kind == b"commit" {
            Some(object.clone())
        } else if *peeled_kind == b"commit" {
            Some(oid(peeled)?)
        } else {
            None
        };
        let optional = |v: &[u8]| -> io::Result<Option<String>> {
            (!v.is_empty())
                .then(|| text(v).map(str::to_owned))
                .transpose()
        };
        let upstream = optional(upstream)?;
        let (ahead_behind, upstream_gone) = parse_upstream_track(upstream.is_some(), text(track)?);
        refs.push(Reference {
            name: text(name)?.to_owned(),
            oid: object,
            commit,
            upstream,
            symbolic: optional(sym)?,
            ahead_behind,
            upstream_gone,
        });
    }
    Ok(refs)
}

/// 读取仓库当前全部引用与储藏选择器到最新提交 OID 的轻量映射（供显隐状态重解析使用）。
pub fn current_ref_oids(
    root: &Path,
    git_dir: &Path,
) -> io::Result<std::collections::BTreeMap<String, Oid>> {
    current_ref_oids_cancellable(root, git_dir, None)
}

/// 控制 `read_tips_with_mode` 是否拉取拓扑提交图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitLoadMode<'a> {
    /// 按正常分页读取拓扑提交图。
    Full {
        /// 查询起点引用 OID 列表；为空时遍历全部引用。
        tips: &'a [Oid],
        /// 本次最多返回的提交条数。
        limit: usize,
    },
    /// 仅读取 `HEAD` 单笔提交（供独立 `execute_action` 核验 Commit/Amend 后态）。
    HeadOnly,
    /// 不读取提交图，仅核对检出、状态、引用、储藏与引用日志。
    MetadataOnly {
        /// 需校验仍存在的引用 OID 列表。
        tips: &'a [Oid],
    },
}

/// 可协作取消的当前全部引用与储藏选择器映射读取（不计算 `upstream:track` 图遍历）。
pub fn current_ref_oids_cancellable(
    root: &Path,
    _git_dir: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<std::collections::BTreeMap<String, Oid>> {
    let mut map = std::collections::BTreeMap::new();
    let raw_refs = run_cancellable(
        root,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
            "refs/stash",
        ],
        &[],
        false,
        cancel,
    )?;
    let mut has_stash = false;
    for line in raw_refs.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let f = line.split(|b| *b == 0).collect::<Vec<_>>();
        let [name, object, kind, peeled, peeled_kind] = f.as_slice() else {
            return Err(malformed());
        };
        let name = text(name)?;
        if name == "refs/stash" {
            has_stash = true;
        }
        let commit = if *kind == b"commit" {
            Some(oid(object)?)
        } else if *peeled_kind == b"commit" {
            Some(oid(peeled)?)
        } else {
            None
        };
        if let Some(commit) = commit {
            map.insert(name.to_owned(), commit);
        }
    }
    if has_stash
        && let Ok(raw) = run_cancellable(
            root,
            &[
                "log",
                "-g",
                "--max-count=500",
                "--no-notes",
                "-z",
                "--pretty=tformat:%H%x00%gd%x00%cI%x00%gs",
                "refs/stash",
                "--",
            ],
            &[],
            false,
            cancel,
        )
        && let Ok(entries) = log_entries(&raw)
    {
        for e in entries {
            map.insert(e.selector, e.oid);
        }
    }
    Ok(map)
}

/// 将 `%B` 提交消息拆分为首行非空主题与后续多行正文（保留内部空行与缩进）。
fn split_commit_message(raw: &str) -> (String, String) {
    let mut lines = raw.split('\n');
    let mut subject = String::new();
    for line in &mut lines {
        let trimmed = line.trim_end_matches('\r').trim();
        if !trimmed.is_empty() {
            subject = trimmed.to_owned();
            break;
        }
    }
    let body_lines: Vec<&str> = lines
        .map(|l| l.trim_end_matches('\r'))
        .skip_while(|l| l.trim().is_empty())
        .collect();
    let body = body_lines.join("\n").trim_end().to_owned();
    (subject, body)
}

/// 主题和作者允许显示旧编码的替代字符，命令寻址仅使用完整 OID。
fn commits(data: &[u8]) -> io::Result<Vec<Commit>> {
    let rows = records(data)?;
    let (rows, tail) = rows.as_chunks::<5>();
    if !tail.is_empty() {
        return Err(malformed());
    }
    rows.iter()
        .map(|f| {
            let raw_msg = String::from_utf8_lossy(f[4]);
            let (subject, body) = split_commit_message(&raw_msg);
            Ok(Commit {
                oid: oid(f[0])?,
                parents: f[1]
                    .split(|b| *b == b' ')
                    .filter(|p| !p.is_empty())
                    .map(oid)
                    .collect::<io::Result<_>>()?,
                author: String::from_utf8_lossy(f[2]).into_owned(),
                time: text(f[3])?.into(),
                subject,
                body,
            })
        })
        .collect()
}

/// 引用日志和储藏保留选择器及底层提交，不解释日志消息。
fn log_entries(data: &[u8]) -> io::Result<Vec<LogEntry>> {
    let rows = records(data)?;
    let (rows, tail) = rows.as_chunks::<4>();
    if !tail.is_empty() {
        return Err(malformed());
    }
    rows.iter()
        .map(|f| {
            Ok(LogEntry {
                oid: oid(f[0])?,
                selector: text(f[1])?.into(),
                time: text(f[2])?.into(),
                subject: String::from_utf8_lossy(f[3]).into_owned(),
            })
        })
        .collect()
}

/// 全部查询固定到当前已登记 checkout。按拓扑扩展更多行时重新核对顶部，防止翻页错位。
pub fn read(
    root: &Path,
    checkout: &CheckoutIdentity,
    start: Option<&Oid>,
    limit: usize,
) -> io::Result<History> {
    read_tips(
        root,
        checkout,
        start.map_or(&[], std::slice::from_ref),
        limit,
    )
}

/// 在一次拓扑遍历中合并多条历史，共同祖先只出现一次。空集合保持所有引用语义。
pub fn read_tips(
    root: &Path,
    checkout: &CheckoutIdentity,
    tips: &[Oid],
    limit: usize,
) -> io::Result<History> {
    read_tips_cancellable(root, checkout, tips, limit, None)
}

/// 可取消的多引用历史快照读取。各个 Git 调用之间检查取消令牌并并发执行独立查询。
pub fn read_tips_cancellable(
    root: &Path,
    checkout: &CheckoutIdentity,
    tips: &[Oid],
    limit: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<History> {
    read_tips_with_mode(root, checkout, CommitLoadMode::Full { tips, limit }, cancel)
}

/// 仅读取检出状态、引用、储藏与引用日志，跳过提交图遍历（供无漂移复核与非提交后态核验）。
pub fn read_metadata_cancellable(
    root: &Path,
    checkout: &CheckoutIdentity,
    tips: &[Oid],
    cancel: Option<&CancelToken>,
) -> io::Result<History> {
    read_tips_with_mode(
        root,
        checkout,
        CommitLoadMode::MetadataOnly { tips },
        cancel,
    )
}

/// 读取检出元数据及 `HEAD` 单笔提交（供 `CommitIndex` / `AmendCommit` 后态核验）。
pub fn read_head_commit_only(
    root: &Path,
    checkout: &CheckoutIdentity,
    cancel: Option<&CancelToken>,
) -> io::Result<History> {
    read_tips_with_mode(root, checkout, CommitLoadMode::HeadOnly, cancel)
}

/// 读取单个指定提交的元数据（供过滤视图未包含 `HEAD` 时兜底核验提交父节点与主题）。
pub fn read_single_commit(root: &Path, target: &Oid) -> io::Result<Option<Commit>> {
    let raw = run_cancellable(
        root,
        &[
            "log",
            "-n",
            "1",
            "--no-notes",
            "-z",
            "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%B",
            target.as_str(),
            "--",
        ],
        &[],
        false,
        None,
    )?;
    Ok(commits(&raw)?.into_iter().next())
}

/// 并发读取多引用历史快照，按 `CommitLoadMode` 决定是否遍历完整提交图。
pub fn read_tips_with_mode(
    root: &Path,
    checkout: &CheckoutIdentity,
    mode: CommitLoadMode<'_>,
    cancel: Option<&CancelToken>,
) -> io::Result<History> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let primary_only = checkout.git_dir == checkout.repo.common.path;
    let (before_res, state_res, refs_res) = std::thread::scope(|scope| {
        let before_t = scope.spawn(|| inspect_checkout_cancellable(root, primary_only, cancel));
        let state_t = scope.spawn(|| read_status_cancellable(root, &checkout.git_dir, cancel));
        let refs_t = scope.spawn(|| {
            run_cancellable(
                root,
                &[
                    "for-each-ref",
                    "--sort=refname",
                    "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)%00%(upstream)%00%(symref)%00%(upstream:track,nobracket)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                    "refs/stash",
                ],
                &[],
                false,
                cancel,
            )
            .and_then(|raw| references(&raw))
        });
        (
            before_t
                .join()
                .map_err(|_| io::Error::other("读取检出状态线程异常终止"))
                .and_then(|r| r),
            state_t
                .join()
                .map_err(|_| io::Error::other("读取工作区状态线程异常终止"))
                .and_then(|r| r),
            refs_t
                .join()
                .map_err(|_| io::Error::other("读取引用列表线程异常终止"))
                .and_then(|r| r),
        )
    });
    let before = before_res?;
    let state = state_res?;
    let refs = refs_res?;
    let logs = |key: &str| -> io::Result<Vec<LogEntry>> {
        log_entries(&run_cancellable(
            root,
            &[
                "log",
                "-g",
                "--max-count=500",
                "--no-notes",
                "-z",
                "--pretty=tformat:%H%x00%gd%x00%cI%x00%gs",
                key,
                "--",
            ],
            &[],
            false,
            cancel,
        )?)
    };
    let has_stash = refs.iter().any(|r| r.name == "refs/stash");
    let has_head = before.oid.is_some();
    let ref_commits: std::collections::BTreeSet<&Oid> =
        refs.iter().filter_map(|r| r.commit.as_ref()).collect();
    let run_full_eager = match mode {
        CommitLoadMode::Full { tips, .. } => {
            (has_head || !ref_commits.is_empty())
                && (tips.is_empty() || tips.iter().all(|id| ref_commits.contains(id)))
        }
        _ => false,
    };
    let read_full = |tips: &[Oid], limit: usize| -> io::Result<(Vec<Commit>, bool)> {
        let clamped = limit.clamp(1, 10000);
        let count = format!("--max-count={}", clamped + 1);
        let mut args = vec![
            "log",
            "--topo-order",
            "--no-notes",
            "-z",
            "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%B",
            &count,
        ];
        if tips.is_empty() {
            args.push("--all");
        } else {
            args.extend(tips.iter().map(Oid::as_str));
        }
        args.push("--");
        let mut list = commits(&run_cancellable(root, &args, &[], false, cancel)?)?;
        let more = list.len() > clamped;
        list.truncate(clamped);
        Ok((list, more))
    };
    let (stashes_res, reflog_res, eager_commits_res) = std::thread::scope(|scope| {
        let stash_t = scope.spawn(|| {
            if has_stash {
                logs("refs/stash")
            } else {
                Ok(vec![])
            }
        });
        let reflog_t = scope.spawn(|| if has_head { logs("HEAD") } else { Ok(vec![]) });
        let commits_t = scope.spawn(|| match mode {
            CommitLoadMode::Full { tips, limit } if run_full_eager => read_full(tips, limit),
            CommitLoadMode::HeadOnly if has_head => {
                let raw = run_cancellable(
                    root,
                    &[
                        "log",
                        "-n",
                        "1",
                        "--no-notes",
                        "-z",
                        "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%B",
                        "HEAD",
                        "--",
                    ],
                    &[],
                    false,
                    cancel,
                )?;
                Ok((commits(&raw)?, false))
            }
            _ => Ok((vec![], false)),
        });
        (
            stash_t
                .join()
                .map_err(|_| io::Error::other("读取储藏日志线程异常终止"))
                .and_then(|r| r),
            reflog_t
                .join()
                .map_err(|_| io::Error::other("读取引用日志线程异常终止"))
                .and_then(|r| r),
            commits_t
                .join()
                .map_err(|_| io::Error::other("读取提交历史线程异常终止"))
                .and_then(|r| r),
        )
    });
    let stashes = stashes_res?;
    let reflog = reflog_res?;
    let (mut history, mut has_more) = eager_commits_res?;
    let tips_to_check: &[Oid] = match mode {
        CommitLoadMode::Full { tips, .. } | CommitLoadMode::MetadataOnly { tips } => tips,
        CommitLoadMode::HeadOnly => &[],
    };
    let available = refs
        .iter()
        .filter_map(|r| r.commit.as_ref())
        .chain(stashes.iter().chain(&reflog).map(|e| &e.oid))
        .collect::<std::collections::BTreeSet<_>>();
    if tips_to_check.iter().any(|id| !available.contains(id)) {
        return Err(io::Error::other("所选引用已移动或失效，请刷新"));
    }
    if let CommitLoadMode::Full { tips, limit } = mode
        && !run_full_eager
        && (has_head || !available.is_empty())
    {
        let (list, more) = read_full(tips, limit)?;
        history = list;
        has_more = more;
    }
    if !verify_checkout_unchanged(root, &before, cancel)? {
        return Err(io::Error::other("读取期间仓引用变化，请刷新"));
    }
    Ok(History {
        checkout: checkout.clone(),
        head: before.head,
        oid: before
            .oid
            .as_deref()
            .map(|v| Oid::parse(v).ok_or_else(malformed))
            .transpose()?,
        remotes: before.remotes,
        occupied: before.occupied,
        status: state,
        refs,
        commits: history,
        has_more,
        stashes,
        reflog,
    })
}

/// 增量分页读取拓扑历史。仅执行一次 `git log --skip` 查询并核验 HEAD 未发生漂移。
pub fn read_page_cancellable(
    root: &Path,
    checkout: &CheckoutIdentity,
    tips: &[Oid],
    expected_head: Option<&Oid>,
    skip: usize,
    limit: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<(Vec<Commit>, bool)> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let before =
        inspect_checkout_cancellable(root, checkout.git_dir == checkout.repo.common.path, cancel)?;
    if before.oid.as_deref() != expected_head.map(Oid::as_str) {
        return Err(io::Error::other("引用或 HEAD 已变化，请按 ⌘R 刷新"));
    }
    let limit = limit.clamp(1, 10000);
    let skip_arg = format!("--skip={skip}");
    let count_arg = format!("--max-count={}", limit + 1);
    let mut args = vec![
        "log",
        "--topo-order",
        "--no-notes",
        "-z",
        "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%B",
        &skip_arg,
        &count_arg,
    ];
    if tips.is_empty() {
        args.push("--all");
    } else {
        args.extend(tips.iter().map(Oid::as_str));
    }
    args.push("--");
    let mut list = commits(&run_cancellable(root, &args, &[], false, cancel)?)?;
    let has_more = list.len() > limit;
    list.truncate(limit);
    if !verify_checkout_unchanged(root, &before, cancel)? {
        return Err(io::Error::other("读取期间仓引用变化，请刷新"));
    }
    Ok((list, has_more))
}

/// 只遍历给定的一批提交。禁用重命名合并，旧路径与新路径都能命中。
pub fn search_loaded(
    root: &Path,
    commits: &[Commit],
    mode: HistorySearch,
    term: &str,
) -> io::Result<std::collections::BTreeSet<Oid>> {
    search_loaded_cancellable(root, commits, mode, term, None)
}

/// 可协作取消的提交路径与变更内容检索。
pub fn search_loaded_cancellable(
    root: &Path,
    commits: &[Commit],
    mode: HistorySearch,
    term: &str,
    cancel: Option<&CancelToken>,
) -> io::Result<std::collections::BTreeSet<Oid>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if term.is_empty()
        || term.len() > 256
        || term.chars().any(char::is_control)
        || commits.len() > 200
    {
        return Err(io::Error::other(
            "请输入不含控制字符的搜索文字，最多 256 字节",
        ));
    }
    if commits.is_empty() {
        return Ok(Default::default());
    }
    check_filters(root)?;
    let mut args = vec![
        "log",
        "--no-walk=unsorted",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-notes",
        "--root",
        "--diff-merges=separate",
        "--name-only",
        "-z",
        "--pretty=tformat:%x00%H",
    ];
    let mut pattern = String::from("-G");
    if mode == HistorySearch::Delta {
        // -G 使用扩展正则表达式。用户输入只作字面量，所有元字符都转义。
        for c in term.chars() {
            if r"\.^$[]{}()*+?|".contains(c) {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        args.push(&pattern);
    }
    args.extend(commits.iter().map(|c| c.oid.as_str()));
    args.push("--");
    let bytes = run_cancellable(root, &args, &[], false, cancel)?;
    let matches = search_records(&bytes, mode, term)?;
    if matches
        .iter()
        .any(|id| !commits.iter().any(|c| &c.oid == id))
    {
        return Err(malformed());
    }
    Ok(matches)
}

/// 全仓范围只读历史检索（突破当前已加载分页窗口，最多返回 `limit` 条提交及是否截断标记）。
/// 保留全局 `--literal-pathspecs` 防护：路径模式在 Rust 侧按大小写不敏感子串过滤，支持任意层级子目录与特殊字符。
pub fn search_full_cancellable(
    root: &Path,
    tips: &[Oid],
    mode: FullHistorySearch,
    term: &str,
    limit: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<(Vec<Commit>, bool)> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let trimmed = term.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok((vec![], false));
    }
    if term.len() > 256 || term.chars().any(char::is_control) {
        return Err(io::Error::other(
            "请输入不含控制字符的搜索文字，最多 256 字节",
        ));
    }
    check_filters_cancellable(root, cancel)?;
    let effective_limit = limit.clamp(1, 500);
    if mode == FullHistorySearch::Path {
        // 先用受限扫描提取命中路径的提交 OID，再回查完整提交元数据（始终保留 --literal-pathspecs）。
        let mut scan_args = vec![
            "log",
            "--topo-order",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-notes",
            "--root",
            "--diff-merges=separate",
            "--name-only",
            "-z",
            "--max-count=5000",
            "--pretty=tformat:%x00%H",
        ];
        if tips.is_empty() {
            scan_args.push("--all");
        } else {
            scan_args.extend(tips.iter().map(Oid::as_str));
        }
        scan_args.push("--");
        let bytes = run_cancellable(root, &scan_args, &[], false, cancel)?;
        let matched = search_records(&bytes, HistorySearch::Path, trimmed)?;
        if matched.is_empty() {
            return Ok((vec![], false));
        }
        let ordered: Vec<Oid> = matched.into_iter().collect();
        let mut found: Vec<(i64, Commit)> = Vec::new();
        for batch in ordered.chunks(200) {
            let mut fetch_args = vec![
                "log",
                "--no-walk",
                "--no-color",
                "--no-notes",
                "-z",
                "--pretty=tformat:%at%x00%H%x00%P%x00%an%x00%aI%x00%B",
            ];
            fetch_args.extend(batch.iter().map(Oid::as_str));
            fetch_args.push("--");
            let raw = run_cancellable(root, &fetch_args, &[], false, cancel)?;
            let rows = records(&raw)?;
            let (chunks, tail) = rows.as_chunks::<6>();
            if !tail.is_empty() {
                return Err(malformed());
            }
            for f in chunks {
                let epoch = text(f[0])?.trim().parse::<i64>().unwrap_or(0);
                let raw_msg = String::from_utf8_lossy(f[5]);
                let (subject, body) = split_commit_message(&raw_msg);
                found.push((
                    epoch,
                    Commit {
                        oid: oid(f[1])?,
                        parents: f[2]
                            .split(|b| *b == b' ')
                            .filter(|p| !p.is_empty())
                            .map(oid)
                            .collect::<io::Result<_>>()?,
                        author: String::from_utf8_lossy(f[3]).into_owned(),
                        time: text(f[4])?.into(),
                        subject,
                        body,
                    },
                ));
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.oid.cmp(&b.1.oid)));
        let truncated = found.len() > effective_limit;
        found.truncate(effective_limit);
        return Ok((found.into_iter().map(|(_, c)| c).collect(), truncated));
    }
    let max_arg = format!("--max-count={}", effective_limit + 1);
    let mut args = vec![
        "log",
        "--topo-order",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-notes",
        "-z",
        "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%B",
        &max_arg,
    ];
    let mode_arg = match mode {
        FullHistorySearch::Message => {
            args.push("--fixed-strings");
            args.push("--regexp-ignore-case");
            format!("--grep={term}")
        }
        FullHistorySearch::Author => {
            args.push("--fixed-strings");
            args.push("--regexp-ignore-case");
            format!("--author={term}")
        }
        FullHistorySearch::Delta => format!("-S{term}"),
        FullHistorySearch::Path => return Ok((vec![], false)),
    };
    args.push(mode_arg.as_str());
    if tips.is_empty() {
        args.push("--all");
    } else {
        args.extend(tips.iter().map(Oid::as_str));
    }
    args.push("--");
    let bytes = run_cancellable(root, &args, &[], false, cancel)?;
    let mut list = commits(&bytes)?;
    let truncated = list.len() > effective_limit;
    list.truncate(effective_limit);
    Ok((list, truncated))
}

/// NUL 空字段标识提交头。换行和看似对象号的文件名不能改变后续路径归属。
fn search_records(
    bytes: &[u8],
    mode: HistorySearch,
    term: &str,
) -> io::Result<std::collections::BTreeSet<Oid>> {
    let mut matches = std::collections::BTreeSet::new();
    let mut data = records(bytes)?.into_iter();
    let mut current = None;
    let query = term.to_lowercase();
    while let Some(row) = data.next() {
        if row.is_empty() {
            current = Some(oid(data.next().ok_or_else(malformed)?)?);
        } else {
            let id = current.as_ref().ok_or_else(malformed)?;
            if mode == HistorySearch::Delta
                || String::from_utf8_lossy(row).to_lowercase().contains(&query)
            {
                matches.insert(id.clone());
            }
        }
    }
    Ok(matches)
}

/// 固定右侧提交和精确相对路径，按需读取行来源。不能使用当前分支代替历史版本。
pub fn origins(root: &Path, commit: &Oid, path: &Path) -> io::Result<Vec<LineOrigin>> {
    origins_cancellable(root, commit, path, None)
}

/// 可协作取消的逐行作者查询。
pub fn origins_cancellable(
    root: &Path,
    commit: &Oid,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<LineOrigin>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    check_filters_cancellable(root, cancel)?;
    let data = run_cancellable(
        root,
        &[
            "blame",
            "--no-textconv",
            "--line-porcelain",
            "--no-progress",
            commit.as_str(),
            "--",
        ],
        &[path],
        false,
        cancel,
    )?;
    if looks_binary_prefix(&data) {
        return Ok(Vec::new());
    }
    parse_origins(&data)
}

/// 解析 `author-tz` 偏移（如 `+0800` / `-0500`）为秒数。
fn parse_tz_offset(raw: &str) -> i64 {
    let s = raw.trim();
    if s.len() != 5 {
        return 0;
    }
    let sign = match s.as_bytes()[0] {
        b'+' => 1i64,
        b'-' => -1i64,
        _ => return 0,
    };
    let (Ok(hh), Ok(mm)) = (s[1..3].parse::<i64>(), s[3..5].parse::<i64>()) else {
        return 0;
    };
    if hh > 23 || mm > 59 {
        return 0;
    }
    sign * (hh * 3600 + mm * 60)
}

/// 将 Unix 秒时间戳与时区偏移格式化为 `YYYY-MM-DD`（Howard Hinnant 公历换算算法）。
fn format_unix_date(epoch_secs: i64, tz_offset_secs: i64) -> String {
    let local = epoch_secs.saturating_add(tz_offset_secs);
    let days = local.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

/// 查询当前工作区文件的逐行来源（包含尚未提交的本地修改行）。
pub fn origins_working_cancellable(
    root: &Path,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<LineOrigin>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if let Ok(mut f) = std::fs::File::open(root.join(path)) {
        let mut buf = [0u8; 8192];
        if let Ok(n) = f.read(&mut buf)
            && buf[..n].contains(&0)
        {
            return Ok(Vec::new());
        }
    }
    check_filters_cancellable(root, cancel)?;
    let data = run_cancellable(
        root,
        &[
            "blame",
            "--no-textconv",
            "--line-porcelain",
            "--no-progress",
            "--",
        ],
        &[path],
        false,
        cancel,
    )?;
    if looks_binary_prefix(&data) {
        return Ok(Vec::new());
    }
    parse_origins(&data)
}

/// 查询暂存区文件的逐行来源：读取 `:path` 内容并对照 `HEAD` 执行 `blame --contents -`。
pub fn origins_index_cancellable(
    root: &Path,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<LineOrigin>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if !work_path(path) {
        return Err(io::Error::other("Git 文件路径越界"));
    }
    check_filters_cancellable(root, cancel)?;
    let rel = path.to_str().ok_or_else(malformed)?;
    let spec = format!(":{rel}");
    let staged = run_cancellable(root, &["show", "--no-textconv", &spec], &[], false, cancel)?;
    if looks_binary_prefix(&staged) {
        return Ok(Vec::new());
    }
    let in_head = run_cancellable(
        root,
        &["cat-file", "-e", &format!("HEAD:{rel}")],
        &[],
        false,
        cancel,
    )
    .is_ok();
    if !in_head {
        let zero = Oid::uncommitted();
        let text = String::from_utf8_lossy(&staged);
        let count = text.lines().count();
        return Ok((0..count)
            .map(|_| LineOrigin {
                oid: zero.clone(),
                author: "未提交".into(),
                time: String::new(),
                subject: "暂存区新增文件".into(),
            })
            .collect());
    }
    let mut cmd = command(
        root,
        &[
            "blame",
            "--no-textconv",
            "--line-porcelain",
            "--no-progress",
            "--contents",
            "-",
            "HEAD",
            "--",
        ],
    );
    cmd.arg(path);
    let output = super::run_child_captured(
        cmd,
        "blame",
        MAX_OUTPUT,
        super::READ_TIMEOUT,
        cancel,
        Some(&staged),
    )?;
    if !output.status.success() {
        return Err(io::Error::other(super::format_git_failure(
            "Git blame 查询",
            output.status,
            &output.stderr,
            &[],
        )));
    }
    parse_origins(&output.stdout)
}

/// 读取指定相对路径的完整文件提交历史（启用 `--follow` 追踪重命名）。
pub fn file_history_cancellable(
    root: &Path,
    path: &Path,
    limit: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<Commit>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    check_filters_cancellable(root, cancel)?;
    let limit = limit.clamp(1, 200);
    let count = format!("--max-count={limit}");
    let data = run_cancellable(
        root,
        &[
            "log",
            "--follow",
            "--no-notes",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%B",
            &count,
            "--",
        ],
        &[path],
        false,
        cancel,
    )?;
    commits(&data)
}

/// 每条记录须含完整对象、目标行号、作者与原文分隔。忽略实际代码，防止正文冒充元信息。
fn parse_origins(data: &[u8]) -> io::Result<Vec<LineOrigin>> {
    if data.is_empty() {
        return Ok(vec![]);
    }
    let mut lines = data
        .strip_suffix(b"\n")
        .ok_or_else(malformed)?
        .split(|c| *c == b'\n');
    let mut origins = vec![];
    while let Some(header) = lines.next() {
        let mut fields = header.split(|c| *c == b' ');
        let raw_id = text(fields.next().ok_or_else(malformed)?)?;
        let (id, uncommitted) =
            if matches!(raw_id.len(), 40 | 64) && raw_id.bytes().all(|b| b == b'0') {
                (Oid::uncommitted(), true)
            } else {
                (Oid::parse(raw_id).ok_or_else(malformed)?, false)
            };
        let position = text(fields.nth(1).ok_or_else(malformed)?)?
            .parse::<usize>()
            .map_err(|_| malformed())?;
        if position != origins.len() + 1 || position > 100_000 {
            return Err(malformed());
        }
        let (mut author, mut subject) = (None, String::new());
        let (mut author_time, mut tz_offset) = (None, 0i64);
        loop {
            let field = lines.next().ok_or_else(malformed)?;
            if field.starts_with(b"\t") {
                break;
            }
            if let Some(name) = field.strip_prefix(b"author ") {
                author = Some(String::from_utf8_lossy(name).into_owned());
            }
            if let Some(raw_t) = field.strip_prefix(b"author-time ") {
                author_time = text(raw_t).ok().and_then(|s| s.parse::<i64>().ok());
            }
            if let Some(raw_tz) = field.strip_prefix(b"author-tz ") {
                tz_offset = text(raw_tz).map(parse_tz_offset).unwrap_or(0);
            }
            if let Some(summary) = field.strip_prefix(b"summary ") {
                subject = String::from_utf8_lossy(summary).into_owned();
            }
        }
        let (author, time, subject) = if uncommitted {
            ("未提交".into(), String::new(), "尚未提交的本地变更".into())
        } else {
            (
                author.ok_or_else(malformed)?,
                author_time
                    .map(|t| format_unix_date(t, tz_offset))
                    .unwrap_or_default(),
                subject,
            )
        };
        origins.push(LineOrigin {
            oid: id,
            author,
            time,
            subject,
        });
    }
    Ok(origins)
}

/// 提交对比只允许直接父对象，防止 UI 的旧父行与新提交混用。
fn pair(commit: &Commit, parent: usize) -> io::Result<Side> {
    if parent != 0 && parent >= commit.parents.len() {
        return Err(malformed());
    }
    Ok(Side::Commit {
        parent: commit.parents.get(parent).cloned(),
        oid: commit.oid.clone(),
    })
}

/// 与父提交对比，初始提交使用 Git 的空树语义。
pub fn changed(root: &Path, commit: &Commit, parent: usize) -> io::Result<Vec<Change>> {
    changed_cancellable(root, commit, parent, None)
}

/// 可协作取消的提交变更文件列表查询。
pub fn changed_cancellable(
    root: &Path,
    commit: &Commit,
    parent: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<Change>> {
    let side = pair(commit, parent)?;
    range_cancellable(root, side, cancel)
}

/// 初始基线到任务 HEAD 的文件列表沿用同一套 Git 路径与重命名解析。
pub fn range(root: &Path, side: Side) -> io::Result<Vec<Change>> {
    range_cancellable(root, side, None)
}

/// 可协作取消的两提交间文件差异列表查询。
pub fn range_cancellable(
    root: &Path,
    side: Side,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<Change>> {
    let Side::Commit { parent, oid } = &side else {
        return Err(malformed());
    };
    let mut args = vec![
        "diff-tree",
        "--root",
        "--no-commit-id",
        "--no-ext-diff",
        "--no-textconv",
        "-r",
        "--name-status",
        "-z",
        "--find-renames",
    ];
    if let Some(previous) = parent {
        args.push(previous.as_str())
    }
    args.extend([oid.as_str(), "--"]);
    let data = run_cancellable(root, &args, &[], false, cancel)?;
    let mut fields = records(&data)?.into_iter();
    let mut rows = vec![];
    while let Some(code) = fields.next() {
        let code = char::from(*code.first().ok_or_else(malformed)?);
        let previous = if matches!(code, 'R' | 'C') {
            Some(file(fields.next().ok_or_else(malformed)?)?)
        } else {
            None
        };
        let path = file(fields.next().ok_or_else(malformed)?)?;
        rows.push(Change {
            code,
            path,
            previous,
            side: side.clone(),
        });
    }
    Ok(rows)
}

/// 统一生成索引、工作区和提交补丁，不运行 textconv、外部 diff 或工作区脚本。
pub fn diff(root: &Path, change: &Change) -> io::Result<Vec<u8>> {
    diff_cancellable(root, change, None)
}

/// 可协作取消的单文件差异补丁查询。
pub fn diff_cancellable(
    root: &Path,
    change: &Change,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<u8>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    check_filters_cancellable(root, cancel)?;
    let mut args = vec!["diff"];
    match &change.side {
        Side::Index => args.push("--cached"),
        Side::Working | Side::Conflict => {}
        Side::New => args.push("--no-index"),
        Side::Commit { .. } => {
            args = vec!["diff-tree", "--root", "--no-commit-id", "-r", "-p"];
        }
        Side::TreeToWorking { .. } => {
            return Err(io::Error::other("检查点到工作区差异请通过影子库适配器读取"));
        }
    }
    let paths = change
        .previous
        .iter()
        .chain(std::iter::once(&change.path))
        .map(|p| p.as_path())
        .collect::<Vec<_>>();
    args.extend([
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--full-index",
        "--unified=3",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ]);
    if change.side != Side::New {
        args.push("--find-renames")
    }
    if let Side::Commit { parent, oid } = &change.side {
        args.extend(parent.iter().map(Oid::as_str));
        args.push(oid.as_str());
    }
    args.push("--");
    if change.side == Side::New {
        args.push(if cfg!(windows) { "NUL" } else { "/dev/null" })
    }
    run_cancellable(root, &args, &paths, change.side == Side::New, cancel)
}

/// 仅退出码 1 表示明确的非祖先，缺对象等故障须暂停判断。
pub fn ancestor(root: &Path, base: &Oid, tip: &Oid) -> io::Result<bool> {
    match query(
        root,
        &["merge-base", "--is-ancestor", base.as_str(), tip.as_str()],
    )?
    .status
    .code()
    {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(io::Error::other("无法核实合并关系，请核对对象和浅克隆边界")),
    }
}

/// 仓库文件只读预览结果，区分文本、二进制与截断。
#[derive(Clone, Debug)]
pub struct RepoFilePreview {
    /// 文本文件内容；二进制文件时为 `None`。
    pub text: Option<String>,
    /// 是否检测到二进制内容（包含空字节或非 UTF-8 序列）。
    pub binary: bool,
    /// 文件大小是否超出预览上限（512 KiB）。
    pub truncated: bool,
    /// 文件原始或已读取字节数。
    pub bytes: u64,
}

/// 单次仓库文件列表上限，防止超大单仓耗尽桌面内存。
const MAX_REPO_FILES: usize = 50_000;
/// 单文件只读预览字节上限（512 KiB）。
const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// 读取指定提交或当前检出索引中的全部仓内相对路径。
pub fn list_files_cancellable(
    root: &Path,
    oid: Option<&Oid>,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<PathBuf>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let raw = match oid {
        Some(id) => run_cancellable(
            root,
            &["ls-tree", "-r", "-z", "--name-only", id.as_str()],
            &[],
            false,
            cancel,
        )?,
        None => run_cancellable(
            root,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
            &[],
            false,
            cancel,
        )?,
    };
    let mut paths = Vec::new();
    for entry in raw.split(|b| *b == 0) {
        if entry.is_empty() {
            continue;
        }
        if let Ok(path) = decode_path(entry)
            && work_path(&path)
        {
            paths.push(path);
            if paths.len() >= MAX_REPO_FILES {
                break;
            }
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// 安全截断 UTF-8 字节前缀，避免把多字节汉字截成无效序列。
fn utf8_prefix(bytes: &[u8]) -> Result<&str, std::str::Utf8Error> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(err) if err.error_len().is_none() => std::str::from_utf8(&bytes[..err.valid_up_to()]),
        Err(err) => Err(err),
    }
}

/// 只读读取指定提交（或工作区/索引引用 `rev_spec`）的单个仓内普通文件原始字节（用于图片预览等二进制安全读取）。
pub fn read_file_bytes_cancellable(
    root: &Path,
    oid: Option<&Oid>,
    path: &Path,
    max_bytes: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<u8>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if !work_path(path) {
        return Err(io::Error::other("文件路径越界"));
    }
    match oid {
        Some(id) => {
            let rel = path
                .to_str()
                .filter(|s| !s.contains('\0') && !s.contains('\n'))
                .ok_or_else(|| io::Error::other("文件路径包含不支持的字符"))?;
            let spec = format!("{}:{rel}", id.as_str());
            read_object_bytes_cancellable(root, &spec, max_bytes, cancel)
        }
        None => {
            let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            let full = root_canon.join(path);
            let meta = full.symlink_metadata()?;
            if !meta.is_file() || !full.canonicalize()?.starts_with(&root_canon) {
                return Err(io::Error::other("目标不是仓内普通文件"));
            }
            if meta.len() > max_bytes as u64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "文件超过预览大小上限",
                ));
            }
            let mut file = std::fs::File::open(&full)?;
            let mut buf = Vec::with_capacity(meta.len().min(max_bytes as u64) as usize);
            file.by_ref()
                .take(max_bytes as u64 + 1)
                .read_to_end(&mut buf)?;
            if buf.len() > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "文件超过预览大小上限",
                ));
            }
            Ok(buf)
        }
    }
}

/// 按任意 Git 对象规格（如 `HEAD:a.png`、`:a.png`、`<oid>^:old.png`）只读读取原始字节并执行大小上限保护。
pub fn read_object_bytes_cancellable(
    root: &Path,
    spec: &str,
    max_bytes: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<u8>> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if spec.is_empty() || spec.contains('\0') || spec.contains('\n') {
        return Err(io::Error::other("对象规格包含不支持的字符"));
    }
    let out = run_cancellable(root, &["show", spec], &[], false, cancel)?;
    if out.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "文件超过预览大小上限",
        ));
    }
    Ok(out)
}

/// 只读读取指定提交或工作区的单个仓内普通文件（上限 512 KiB）。
pub fn read_file_cancellable(
    root: &Path,
    oid: Option<&Oid>,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<RepoFilePreview> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if !work_path(path) {
        return Err(io::Error::other("文件路径越界"));
    }
    let (bytes, total, truncated) = match oid {
        Some(id) => {
            let rel = path
                .to_str()
                .filter(|s| !s.contains('\0') && !s.contains('\n'))
                .ok_or_else(|| io::Error::other("文件路径包含不支持的字符"))?;
            let spec = format!("{}:{rel}", id.as_str());
            let out = run_cancellable(root, &["show", &spec], &[], false, cancel)?;
            let total = out.len() as u64;
            let truncated = out.len() > MAX_PREVIEW_BYTES;
            let slice = if truncated {
                out[..MAX_PREVIEW_BYTES].to_vec()
            } else {
                out
            };
            (slice, total, truncated)
        }
        None => {
            let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            let full = root_canon.join(path);
            let meta = full.symlink_metadata()?;
            if !meta.is_file() || !full.canonicalize()?.starts_with(&root_canon) {
                return Err(io::Error::other("目标不是仓内普通文件"));
            }
            let total = meta.len();
            let mut file = std::fs::File::open(&full)?;
            let mut buf = Vec::new();
            file.by_ref()
                .take(MAX_PREVIEW_BYTES as u64 + 1)
                .read_to_end(&mut buf)?;
            let truncated = buf.len() > MAX_PREVIEW_BYTES || total > MAX_PREVIEW_BYTES as u64;
            if buf.len() > MAX_PREVIEW_BYTES {
                buf.truncate(MAX_PREVIEW_BYTES);
            }
            (buf, total, truncated)
        }
    };
    if bytes.contains(&0) {
        return Ok(RepoFilePreview {
            text: None,
            binary: true,
            truncated,
            bytes: total,
        });
    }
    let parsed = if truncated {
        utf8_prefix(&bytes)
    } else {
        std::str::from_utf8(&bytes)
    };
    match parsed {
        Ok(text) => Ok(RepoFilePreview {
            text: Some(text.to_owned()),
            binary: false,
            truncated,
            bytes: total,
        }),
        Err(_) => Ok(RepoFilePreview {
            text: None,
            binary: true,
            truncated,
            bytes: total,
        }),
    }
}

/// `git diff --numstat -z` 单条变更统计项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffNumstatEntry {
    /// 目标仓内相对路径（重命名/复制时取新路径）。
    pub path: PathBuf,
    /// 新增行数（二进制文件为 `None`）。
    pub added: Option<u64>,
    /// 删除行数（二进制文件为 `None`）。
    pub deleted: Option<u64>,
    /// 是否为二进制文件。
    pub binary: bool,
}

/// 解析 `git diff --numstat -z` 输出，兼容重命名（`add\tdel\t\0old\0new\0`）与特殊字符路径。
fn parse_diff_numstat_z(data: &[u8]) -> io::Result<Vec<DiffNumstatEntry>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = data
        .strip_suffix(&[0])
        .ok_or_else(malformed)?
        .split(|b| *b == 0);
    let mut entries = Vec::new();
    while let Some(rec) = parts.next() {
        if rec.is_empty() {
            continue;
        }
        let mut cols = rec.splitn(3, |b| *b == b'\t');
        let (Some(add_raw), Some(del_raw), Some(path_raw)) =
            (cols.next(), cols.next(), cols.next())
        else {
            return Err(malformed());
        };
        let add_s = text(add_raw)?;
        let del_s = text(del_raw)?;
        let binary = add_s == "-" || del_s == "-";
        let added = if binary {
            None
        } else {
            Some(add_s.parse::<u64>().map_err(|_| malformed())?)
        };
        let deleted = if binary {
            None
        } else {
            Some(del_s.parse::<u64>().map_err(|_| malformed())?)
        };
        let target_raw = if path_raw.is_empty() {
            let _old = parts.next().ok_or_else(malformed)?;
            parts.next().ok_or_else(malformed)?
        } else {
            path_raw
        };
        let path = file(target_raw)?;
        entries.push(DiffNumstatEntry {
            path,
            added,
            deleted,
            binary,
        });
    }
    Ok(entries)
}

/// 可协作取消的差异行数统计查询（通过 `-z` 安全解码路径并先执行过滤器检查）。
pub fn diff_numstat(
    root: &Path,
    staged: bool,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<DiffNumstatEntry>> {
    check_filters_cancellable(root, cancel)?;
    let mut args = vec!["diff", "--numstat", "-z"];
    if staged {
        args.push("--cached");
    }
    args.push("--");
    let raw = run_cancellable(root, &args, &[], false, cancel)?;
    parse_diff_numstat_z(&raw)
}

/// 供 AI 提交说明生成的受控只读仓库上下文原始快照（全部经 `gitspace-git` 采集）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitContextRaw {
    /// 暂存区是否实际存在变更条目（独立于补丁读取结果，避免超限/报错被误判为空）。
    pub has_staged: bool,
    /// 读取已暂存列表或补丁时的非取消错误摘要。
    pub staged_error: Option<String>,
    /// 已暂存补丁是否因体积上限等原因未能完整读取。
    pub staged_diff_truncated: bool,
    /// 已暂存变更 `--stat` 摘要。
    pub staged_stat: String,
    /// 已暂存变更补丁文本。
    pub staged_diff: String,
    /// 工作区变更 `status --short` 摘要（仅暂存区为空时填充）。
    pub working_stat: String,
    /// 工作区未暂存补丁文本（仅暂存区为空时填充）。
    pub working_diff: String,
    /// 未跟踪文件相对路径清单（仅暂存区为空时填充）。
    pub untracked_paths: Vec<PathBuf>,
    /// 最近 N 条提交主题（用于对齐提交风格）。
    pub recent_subjects: Vec<String>,
    /// 当前 `HEAD` 提交完整说明（无提交时为空）。
    pub head_message: String,
}

/// 可协作取消的提交说明上下文采集（含过滤器检查与超时控制）。
pub fn read_commit_context(
    root: &Path,
    recent_limit: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<CommitContextRaw> {
    check_filters_cancellable(root, cancel)?;
    let read_text = |args: &[&str]| -> io::Result<String> {
        match run_cancellable(root, args, &[], false, cancel) {
            Ok(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(e),
            Err(_) => Ok(String::new()),
        }
    };
    let mut staged_error: Option<String> = None;
    let mut staged_diff_truncated = false;
    let mut has_staged = match run_cancellable(
        root,
        &["diff", "--cached", "--name-only", "-z", "--"],
        &[],
        false,
        cancel,
    ) {
        Ok(raw) => raw.iter().any(|&b| b != 0),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
        Err(e) => {
            staged_error = Some(e.to_string());
            false
        }
    };
    let staged_stat = match run_cancellable(
        root,
        &["diff", "--cached", "--stat", "--"],
        &[],
        false,
        cancel,
    ) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
        Err(e) => {
            if staged_error.is_none() {
                staged_error = Some(e.to_string());
            }
            String::new()
        }
    };
    let staged_diff = match run_cancellable(
        root,
        &["diff", "--cached", "--no-color", "--"],
        &[],
        false,
        cancel,
    ) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
        Err(e) => {
            let msg = e.to_string();
            let lower = msg.to_ascii_lowercase();
            if msg.contains("上限") || msg.contains("超过") || lower.contains("truncated") {
                staged_diff_truncated = true;
            }
            staged_error = Some(msg);
            String::new()
        }
    };
    has_staged = has_staged || !staged_stat.trim().is_empty() || !staged_diff.trim().is_empty();
    let (working_stat, working_diff, untracked_paths) = if !has_staged && staged_error.is_none() {
        let st = read_text(&["status", "--short"])?;
        let wt_diff = read_text(&["diff", "--no-color", "--"])?;
        let untracked = match run_cancellable(
            root,
            &["ls-files", "--others", "--exclude-standard", "-z", "--"],
            &[],
            false,
            cancel,
        ) {
            Ok(raw) => raw
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .filter_map(|s| decode_path(s).ok())
                .filter(|p| work_path(p))
                .collect::<Vec<_>>(),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(_) => Vec::new(),
        };
        (st, wt_diff, untracked)
    } else {
        (String::new(), String::new(), Vec::new())
    };
    let limit = recent_limit.clamp(1, 32);
    let max_arg = format!("-n{limit}");
    let recent_subjects = read_text(&["log", &max_arg, "--no-notes", "--format=%s"])?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    let head_message = read_text(&["log", "-n1", "--no-notes", "--format=%B"])?
        .trim()
        .to_owned();
    Ok(CommitContextRaw {
        has_staged,
        staged_error,
        staged_diff_truncated,
        staged_stat,
        staged_diff,
        working_stat,
        working_diff,
        untracked_paths,
        recent_subjects,
        head_message,
    })
}

/// 查询 `base..head` 的第一父链提交（从旧到新），避免将已合并的侧枝提交混入交互式变基列表。
pub fn first_parent_commits(
    root: &Path,
    base: &Oid,
    head: &Oid,
    max: usize,
) -> io::Result<Vec<(Oid, String)>> {
    if base == head {
        return Ok(Vec::new());
    }
    if !ancestor(root, base, head)? {
        return Err(io::Error::other("目标基线不是当前 HEAD 的祖先提交"));
    }
    let max = max.clamp(1, 256);
    let max_arg = format!("--max-count={max}");
    let data = run(
        root,
        &[
            "log",
            "--first-parent",
            "--reverse",
            "--no-decorate",
            "-z",
            &max_arg,
            "--format=%H%x00%s",
            head.as_str(),
            "--not",
            base.as_str(),
            "--",
        ],
        &[],
        false,
    )?;
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = data
        .strip_suffix(&[0])
        .ok_or_else(malformed)?
        .split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(id_raw) = parts.next() {
        let oid = Oid::parse(text(id_raw)?).ok_or_else(malformed)?;
        let subj_raw = parts.next().ok_or_else(malformed)?;
        let subject = String::from_utf8_lossy(subj_raw).into_owned();
        out.push((oid, subject));
    }
    Ok(out)
}

/// 解析 `git stash show --include-untracked --name-status -z` 输出为变更清单。
fn parse_stash_show_z(data: &[u8]) -> io::Result<Vec<Change>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = data
        .strip_suffix(&[0])
        .ok_or_else(malformed)?
        .split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(code_raw) = parts.next() {
        let status = text(code_raw)?;
        let code = status.chars().next().ok_or_else(malformed)?;
        if matches!(code, 'R' | 'C') {
            let old = file(parts.next().ok_or_else(malformed)?)?;
            let new = file(parts.next().ok_or_else(malformed)?)?;
            out.push(Change {
                side: Side::Working,
                code,
                path: new,
                previous: Some(old),
            });
        } else {
            let path = file(parts.next().ok_or_else(malformed)?)?;
            out.push(Change {
                side: Side::Working,
                code,
                path,
                previous: None,
            });
        }
    }
    Ok(out)
}

/// 只读预览指定储藏（`stash@{N}`）包含的文件变更列表（含未跟踪文件）。
pub fn stash_show_stat(root: &Path, selector: &str) -> io::Result<Vec<Change>> {
    let valid_selector = selector
        .strip_prefix("stash@{")
        .and_then(|s| s.strip_suffix('}'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !valid_selector {
        return Err(io::Error::other("储藏选择器格式无效，仅允许 stash@{N}"));
    }
    let data = run(
        root,
        &[
            "stash",
            "show",
            "--include-untracked",
            "--name-status",
            "-z",
            "--",
            selector,
        ],
        &[],
        false,
    )?;
    parse_stash_show_z(&data)
}

#[cfg(test)]
mod tests;
