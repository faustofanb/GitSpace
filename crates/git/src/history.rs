//! 本地 Git 浏览。只执行固定只读命令，不调用分页器、网络、仓库过滤器或外部差异驱动。

use super::{command, decode_path, inspect_checkout, query};
use gitspace_domain::{CheckoutIdentity, history::*};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::Stdio,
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
    if paths.iter().any(|p| !work_path(p)) {
        return Err(io::Error::other("Git 文件路径越界"));
    }
    let mut cmd = command(root, args);
    cmd.args(paths);
    capture(cmd, args.first().copied().unwrap_or(""), no_index)
}

/// 共用输出上限和错误脱敏，临时索引命令也不得产生无界输出。
pub(crate) fn capture(
    mut cmd: std::process::Command,
    name: &str,
    no_index: bool,
) -> io::Result<Vec<u8>> {
    cmd.stderr(Stdio::null()).stdout(Stdio::piped());
    let mut child = cmd.spawn()?;
    let mut out = vec![];
    let result = child
        .stdout
        .take()
        .ok_or_else(malformed)?
        .take(MAX_OUTPUT + 1)
        .read_to_end(&mut out);
    if result.is_err() || out.len() as u64 > MAX_OUTPUT {
        let _ = child.kill();
        let _ = child.wait();
        result?;
        return Err(io::Error::other("单次 Git 输出超过 16 MiB，请缩小查询范围"));
    }
    let status = child.wait()?;
    if !(status.success() || no_index && status.code() == Some(1)) {
        return Err(io::Error::other(format!(
            "Git {} 查询失败，请核对本地对象和权限",
            name
        )));
    }
    Ok(out)
}

/// 即使只读 status 也可能触发仓级 clean 或 process。未知过滤器不得自行执行。
pub(crate) fn check_filters(root: &Path) -> io::Result<()> {
    let config = query(
        root,
        &[
            "config",
            "--includes",
            "--name-only",
            "--null",
            "--get-regexp",
            r"^filter\..*\.(clean|smudge|process)$",
        ],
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
    check_filters(root)?;
    let mut state = status(&run(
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
    )?)?;
    for (file, kind) in [
        ("rebase-merge", "变基"),
        ("rebase-apply", "变基或应用补丁"),
        ("MERGE_HEAD", "合并"),
        ("CHERRY_PICK_HEAD", "优选"),
        ("REVERT_HEAD", "反做"),
        ("sequencer", "序列操作"),
        ("BISECT_START", "二分定位"),
        ("index.lock", "索引被锁定"),
    ] {
        if git_dir.join(file).try_exists()? {
            state.operation = Some(kind.into());
            break;
        }
    }
    Ok(state)
}

/// 引用自身及带注释标签的提交分别处理。符号引用只展示，不用于创建分支。
fn references(data: &[u8]) -> io::Result<Vec<Reference>> {
    let mut refs = vec![];
    for line in data.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let f = line.split(|b| *b == 0).collect::<Vec<_>>();
        let [name, object, kind, peeled, peeled_kind, upstream, sym] = f.as_slice() else {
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
        refs.push(Reference {
            name: text(name)?.to_owned(),
            oid: object,
            commit,
            upstream: optional(upstream)?,
            symbolic: optional(sym)?,
        });
    }
    Ok(refs)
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
            Ok(Commit {
                oid: oid(f[0])?,
                parents: f[1]
                    .split(|b| *b == b' ')
                    .filter(|p| !p.is_empty())
                    .map(oid)
                    .collect::<io::Result<_>>()?,
                author: String::from_utf8_lossy(f[2]).into_owned(),
                time: text(f[3])?.into(),
                subject: String::from_utf8_lossy(f[4]).into_owned(),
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
    let before = inspect_checkout(root, checkout.git_dir == checkout.repo.common.path)?;
    let state = read_status(root, &checkout.git_dir)?;
    let refs = references(&run(
        root,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)%00%(upstream)%00%(symref)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
            "refs/stash",
        ],
        &[],
        false,
    )?)?;
    let logs = |key: &str| -> io::Result<Vec<LogEntry>> {
        log_entries(&run(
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
        )?)
    };
    let stashes = if refs.iter().any(|r| r.name == "refs/stash") {
        logs("refs/stash")?
    } else {
        vec![]
    };
    let reflog = if before.oid.is_some() {
        logs("HEAD")?
    } else {
        vec![]
    };
    if let Some(start) = start
        && !refs.iter().any(|r| r.commit.as_ref() == Some(start))
        && !stashes
            .iter()
            .chain(&reflog)
            .any(|entry| &entry.oid == start)
    {
        return Err(io::Error::other("所选引用已移动或失效，请刷新"));
    }
    let limit = limit.clamp(1, 10000);
    let mut history =
        if start.is_some() || before.oid.is_some() || refs.iter().any(|r| r.commit.is_some()) {
            let count = format!("--max-count={}", limit + 1);
            commits(&run(
                root,
                &[
                    "log",
                    "--topo-order",
                    "--no-notes",
                    "-z",
                    "--pretty=tformat:%H%x00%P%x00%an%x00%aI%x00%s",
                    &count,
                    start.map_or("--all", Oid::as_str),
                    "--",
                ],
                &[],
                false,
            )?)?
        } else {
            vec![]
        };
    let has_more = history.len() > limit;
    history.truncate(limit);
    let after = inspect_checkout(root, checkout.git_dir == checkout.repo.common.path)?;
    if before.oid != after.oid
        || before.head != after.head
        || before.common_dir != after.common_dir
        || before.occupied != after.occupied
    {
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
    let side = pair(commit, parent)?;
    range(root, side)
}

/// 初始基线到任务 HEAD 的文件列表沿用同一套 Git 路径与重命名解析。
pub fn range(root: &Path, side: Side) -> io::Result<Vec<Change>> {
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
    let data = run(root, &args, &[], false)?;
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
    check_filters(root)?;
    let mut args = vec!["diff"];
    match &change.side {
        Side::Index => args.push("--cached"),
        Side::Working | Side::Conflict => {}
        Side::New => args.push("--no-index"),
        Side::Commit { .. } => {
            args = vec!["diff-tree", "--root", "--no-commit-id", "-r", "-p"];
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
    run(root, &args, &paths, change.side == Side::New)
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

#[cfg(test)]
mod tests;
