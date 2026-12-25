//! 临时索引中的文件及局部暂存。发布实际索引由持锁的文件适配器负责。

use super::{
    CancelToken, command, decode_path,
    history::{capture, check_filters, check_filters_cancellable, run_cancellable},
};
use gitspace_domain::history::{Change, Oid, work_path};
use std::{
    io::{self, Write},
    path::Path,
    process::Stdio,
};

/// Git 机器输出和所选行必须对应一个精确路径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    /// 六位 Git 文件模式。
    pub mode: String,
    /// 精确对象名。
    pub oid: Oid,
}

/// 按 Tab 只切分一次，保留路径中的任意其他 Tab。
fn entry(bytes: &[u8], file: &Path, tree: bool) -> io::Result<Option<Blob>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let invalid = || io::Error::other("Git 索引未合并、路径有歧义或对象无效");
    let mut parts = bytes
        .strip_suffix(&[0])
        .ok_or_else(invalid)?
        .splitn(2, |c| *c == b'\t');
    let header = std::str::from_utf8(parts.next().ok_or_else(invalid)?)
        .map_err(io::Error::other)?
        .split(' ')
        .collect::<Vec<_>>();
    if decode_path(parts.next().ok_or_else(invalid)?)? != file {
        return Err(invalid());
    }
    let (mode, id) = match (tree, header.as_slice()) {
        (false, [mode, id, "0"]) | (true, [mode, "blob", id]) => (*mode, *id),
        _ => return Err(invalid()),
    };
    Ok(Some(Blob {
        mode: mode.into(),
        oid: Oid::parse(id).ok_or_else(invalid)?,
    }))
}

/// 未合并文件可以缺失任意一侧，缺失由 None 表达，不能假设三个版本总是齐备。
pub fn unmerged(root: &Path, path: &Path) -> io::Result<[Option<Blob>; 3]> {
    unmerged_cancellable(root, path, None)
}

/// 检查指定相对路径在当前实时索引中是否处于未合并冲突状态（无需依赖旧快照）。
pub fn is_unmerged_path(root: &Path, path: &Path) -> io::Result<bool> {
    if !work_path(path) {
        return Err(io::Error::other("文件路径越界或非法"));
    }
    let bytes = run_cancellable(
        root,
        &["ls-files", "--unmerged", "-z", "--"],
        &[path],
        false,
        None,
    )?;
    Ok(!bytes.is_empty())
}

/// 可协作取消的未合并索引三阶段读取。
pub fn unmerged_cancellable(
    root: &Path,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<[Option<Blob>; 3]> {
    let bytes = run_cancellable(
        root,
        &["ls-files", "--unmerged", "-z", "--"],
        &[path],
        false,
        cancel,
    )?;
    parse_unmerged(&bytes, path)
}

/// 只读取目标文件的阶段 1 至 3，拒绝重复阶段、子模块和不完整记录。
fn parse_unmerged(bytes: &[u8], path: &Path) -> io::Result<[Option<Blob>; 3]> {
    let invalid = || io::Error::other("冲突索引已变化或类型不支持，请重新核对");
    let mut out = [None, None, None];
    let data = bytes.strip_suffix(&[0]).ok_or_else(invalid)?;
    for record in data.split(|b| *b == 0) {
        let mut fields = record.splitn(2, |b| *b == b'\t');
        let meta =
            std::str::from_utf8(fields.next().ok_or_else(invalid)?).map_err(io::Error::other)?;
        if decode_path(fields.next().ok_or_else(invalid)?)? != path {
            return Err(invalid());
        }
        let mut parts = meta.split(' ');
        let mode = parts.next().ok_or_else(invalid)?;
        let oid = Oid::parse(parts.next().ok_or_else(invalid)?).ok_or_else(invalid)?;
        let stage = match parts.next() {
            Some("1") => 0,
            Some("2") => 1,
            Some("3") => 2,
            _ => return Err(invalid()),
        };
        if !matches!(mode, "100644" | "100755" | "120000")
            || parts.next().is_some()
            || out[stage].is_some()
        {
            return Err(invalid());
        }
        out[stage] = Some(Blob {
            mode: mode.into(),
            oid,
        });
    }
    Ok(out)
}

/// 读取索引零阶段或指定树中的文件，缺失和错误严格分开。
pub fn blob(root: &Path, file: &Path, tree: Option<&Oid>) -> io::Result<Option<Blob>> {
    blob_cancellable(root, file, tree, None)
}

/// 可协作取消的索引或指定树文件条目读取。
pub fn blob_cancellable(
    root: &Path,
    file: &Path,
    tree: Option<&Oid>,
    cancel: Option<&CancelToken>,
) -> io::Result<Option<Blob>> {
    let data = match tree {
        None => run_cancellable(
            root,
            &["ls-files", "--stage", "-z", "--"],
            &[file],
            false,
            cancel,
        )?,
        Some(commit) => run_cancellable(
            root,
            &["ls-tree", "-z", commit.as_str(), "--"],
            &[file],
            false,
            cancel,
        )?,
    };
    entry(&data, file, tree.is_some())
}

/// 裸对象字节不经 textconv 或检出过滤器。
pub fn content(root: &Path, entry: &Blob) -> io::Result<Vec<u8>> {
    content_cancellable(root, entry, None)
}

/// 可协作取消的裸 blob 对象字节读取（先用 `cat-file -s` 核对大小，超过 16 MiB 上限时提前拒绝）。
pub fn content_cancellable(
    root: &Path,
    entry: &Blob,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<u8>> {
    let size_raw = run_cancellable(
        root,
        &["cat-file", "-s", entry.oid.as_str()],
        &[],
        false,
        cancel,
    )?;
    if let Ok(size_str) = std::str::from_utf8(&size_raw)
        && let Ok(size) = size_str.trim().parse::<u64>()
        && size > super::DEFAULT_MAX_OUTPUT
    {
        return Err(io::Error::other(format!(
            "历史文件大小（{size} 字节）超过 16 MiB 预览上限"
        )));
    }
    run_cancellable(
        root,
        &["cat-file", "blob", entry.oid.as_str()],
        &[],
        false,
        cancel,
    )
}

/// 批量读取多个 blob 对象字节：先用 `cat-file --batch-check` 过滤缺失、非 blob 或超过 `max_blob_bytes` 的对象，
/// 再用单次 `cat-file --batch` 精确读取二进制帧（避免白读大对象进内存）。
pub fn read_blobs_batch(
    root: &Path,
    oids: &[&Oid],
    max_blob_bytes: u64,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<Option<Vec<u8>>>> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(token) = cancel {
        token.check()?;
    }
    let mut query_input = Vec::with_capacity(oids.len() * 42);
    for id in oids {
        query_input.extend_from_slice(id.as_str().as_bytes());
        query_input.push(b'\n');
    }
    let check_out = super::run_child_captured(
        command(
            root,
            &["cat-file", "--batch-check=%(objecttype) %(objectsize)"],
        ),
        "cat-file-check",
        (oids.len() as u64 * 128 + 4096).max(65536),
        super::READ_TIMEOUT,
        cancel,
        Some(&query_input),
    )?;
    if !check_out.status.success() {
        return Err(io::Error::other(super::format_git_failure(
            "Git 批量对象检查",
            check_out.status,
            &check_out.stderr,
            &[],
        )));
    }
    let lines: Vec<&[u8]> = check_out
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != oids.len() {
        return Err(io::Error::other("Git 批量对象检查输出条目数不匹配"));
    }
    let mut fetch_indices = Vec::new();
    let mut batch_input = Vec::new();
    let mut expected_bytes = 0u64;
    for (idx, line) in lines.iter().enumerate() {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let mut parts = text.split(' ');
        let (Some("blob"), Some(size_str), None) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(size) = size_str.parse::<u64>() else {
            continue;
        };
        if size <= max_blob_bytes {
            fetch_indices.push(idx);
            batch_input.extend_from_slice(oids[idx].as_str().as_bytes());
            batch_input.push(b'\n');
            expected_bytes = expected_bytes.saturating_add(size.saturating_add(128));
        }
    }
    let mut results = vec![None; oids.len()];
    if fetch_indices.is_empty() {
        return Ok(results);
    }
    let max_batch_out = expected_bytes.saturating_add(4096).min(64 * 1024 * 1024);
    let batch_out = super::run_child_captured(
        command(root, &["cat-file", "--batch"]),
        "cat-file-batch",
        max_batch_out,
        super::READ_TIMEOUT,
        cancel,
        Some(&batch_input),
    )?;
    if !batch_out.status.success() {
        return Err(io::Error::other(super::format_git_failure(
            "Git 批量对象读取",
            batch_out.status,
            &batch_out.stderr,
            &[],
        )));
    }
    let mut cursor = 0usize;
    let buf = &batch_out.stdout;
    for idx in fetch_indices {
        let Some(rel_nl) = buf[cursor..].iter().position(|b| *b == b'\n') else {
            return Err(io::Error::other("Git 批量对象输出帧头不完整"));
        };
        let header = std::str::from_utf8(&buf[cursor..cursor + rel_nl])
            .map_err(|_| io::Error::other("Git 批量对象输出帧头非 UTF-8"))?;
        cursor += rel_nl + 1;
        if header.ends_with(" missing") {
            continue;
        }
        let mut parts = header.split(' ');
        let (Some(_oid), Some(kind), Some(size_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(io::Error::other("Git 批量对象输出帧头格式无效"));
        };
        let size = size_str
            .parse::<usize>()
            .map_err(|_| io::Error::other("Git 批量对象大小字段无效"))?;
        let end = cursor
            .checked_add(size)
            .ok_or_else(|| io::Error::other("Git 批量对象大小溢出"))?;
        if end >= buf.len() || buf[end] != b'\n' {
            return Err(io::Error::other("Git 批量对象载荷不完整或缺少帧尾换行"));
        }
        if kind == "blob" && size as u64 <= max_blob_bytes {
            results[idx] = Some(buf[cursor..end].to_vec());
        }
        cursor = end + 1;
    }
    Ok(results)
}

/// 只有原始工作字节和 Git 归一化结果一致才允许选行。
pub fn unconverted(root: &Path, path: &Path) -> io::Result<bool> {
    unconverted_cancellable(root, path, None)
}

/// 可协作取消的原始字节与 Git 归一化一致性核验。
pub fn unconverted_cancellable(
    root: &Path,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> io::Result<bool> {
    check_filters_cancellable(root, cancel)?;
    let raw = run_cancellable(
        root,
        &["hash-object", "--no-filters", "--"],
        &[path],
        false,
        cancel,
    )?;
    let normalized = run_cancellable(root, &["hash-object", "--"], &[path], false, cancel)?;
    Ok(raw == normalized)
}

/// 文件树限定已跟踪和未忽略文件，按原生路径去重，不遍历用户自定义挂载。
pub fn files(root: &Path) -> io::Result<std::collections::BTreeSet<std::path::PathBuf>> {
    let bytes = run_cancellable(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
        ],
        &[],
        false,
        None,
    )?;
    let mut paths = std::collections::BTreeSet::new();
    for raw in bytes.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        let path = decode_path(raw)?;
        if work_path(&path) {
            paths.insert(path);
        }
        if paths.len() > 100_000 {
            return Err(io::Error::other("文件超过十万项，请缩小仓范围"));
        }
    }
    Ok(paths)
}

/// 语义索引指纹只使用模式、完整对象、阶段和原始路径，不依赖 stat 缓存。
pub fn entries(root: &Path, index: Option<&Path>) -> io::Result<Vec<u8>> {
    let mut cmd = command(root, &["ls-files", "--stage", "-z", "--"]);
    if let Some(file) = index {
        cmd.env("GIT_INDEX_FILE", file);
    }
    capture(cmd, "ls-files", false)
}

/// 唯一被批准的路径以外，其余模式、blob、阶段和路径必须逐字节相等。
fn untouched<'a>(all: &'a [u8], change: &Change) -> io::Result<Vec<&'a [u8]>> {
    let mut rows = vec![];
    for row in all.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let path = decode_path(
            row.splitn(2, |c| *c == b'\t')
                .nth(1)
                .ok_or_else(|| io::Error::other("索引记录不完整"))?,
        )?;
        if path != change.path && change.previous.as_ref() != Some(&path) {
            rows.push(row)
        }
    }
    Ok(rows)
}

/// 写入正在批准的内容，失败不接触真实索引。对象落盘后以完整哈希重新读回。
fn write_blob(root: &Path, bytes: &[u8]) -> io::Result<Oid> {
    let mut child = command(root, &["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Git 无输入通道"))?
        .write_all(bytes);
    let output = child.wait_with_output()?;
    written?;
    if !output.status.success() {
        return Err(io::Error::other("未能保存暂存对象"));
    }
    Oid::parse(super::output_line(&output.stdout)?).ok_or_else(|| io::Error::other("无效暂存对象"))
}

/// 无首提交的空仓没有 index，先仅在候选文件创建空索引。
pub fn empty_index(root: &Path, index: &Path) -> io::Result<()> {
    let mut cmd = command(root, &["read-tree", "--empty"]);
    cmd.env("GIT_INDEX_FILE", index);
    capture(cmd, "空索引", false).map(|_| ())
}

/// 对选定路径在临时索引内撤销暂存。改名包含两端，未选条目必须逐字节相同。
pub fn unstage(root: &Path, index: &Path, change: &Change, head: Option<&Oid>) -> io::Result<()> {
    if change.side != gitspace_domain::history::Side::Index
        || !work_path(&change.path)
        || change.previous.iter().any(|p| !work_path(p))
    {
        return Err(io::Error::other("待还原路径无效"));
    }
    let before = entries(root, Some(index))?;
    let mut cmd = command(root, &["-c", "core.splitIndex=false"]);
    cmd.env("GIT_INDEX_FILE", index);
    if let Some(id) = head {
        cmd.args(["reset", "-q", id.as_str(), "--"]);
    } else {
        cmd.args(["update-index", "--force-remove", "--"]);
    }
    cmd.args(change.previous.iter()).arg(&change.path);
    capture(cmd, "取消暂存", false)?;
    let after = entries(root, Some(index))?;
    if before == after || untouched(&before, change)? != untouched(&after, change)? {
        return Err(io::Error::other("取消暂存未生效或影响了未选条目"));
    }
    Ok(())
}

/// 在临时索引上将已暂存修改文件替换为指定的部分取消暂存内容，保留未选条目与索引模式。
pub fn unstage_partial(
    root: &Path,
    index: &Path,
    change: &Change,
    partial: &[u8],
) -> io::Result<()> {
    if change.side != gitspace_domain::history::Side::Index
        || !work_path(&change.path)
        || change.previous.is_some()
    {
        return Err(io::Error::other("待局部取消暂存的路径无效"));
    }
    check_filters(root)?;
    let before = entries(root, Some(index))?;
    let mut ls_cmd = command(root, &["ls-files", "--stage", "-z", "--"]);
    ls_cmd.env("GIT_INDEX_FILE", index).arg(&change.path);
    let item = entry(&capture(ls_cmd, "ls-files", false)?, &change.path, false)?
        .filter(|b| matches!(b.mode.as_str(), "100644" | "100755"))
        .ok_or_else(|| io::Error::other("请核对原始索引模式"))?;
    let id = write_blob(root, partial)?;
    let mut cmd = command(
        root,
        &[
            "-c",
            "core.splitIndex=false",
            "-c",
            "core.untrackedCache=false",
            "update-index",
            "--cacheinfo",
            &item.mode,
            id.as_str(),
        ],
    );
    cmd.env("GIT_INDEX_FILE", index).arg(&change.path);
    capture(cmd, "局部取消暂存", false)?;
    let after = entries(root, Some(index))?;
    if before == after || untouched(&before, change)? != untouched(&after, change)? {
        return Err(io::Error::other("局部取消暂存未生效或影响了未选条目"));
    }
    let expected = Blob { oid: id, ..item };
    let mut verify_cmd = command(root, &["ls-files", "--stage", "-z", "--"]);
    verify_cmd.env("GIT_INDEX_FILE", index).arg(&change.path);
    let staged = entry(
        &capture(verify_cmd, "ls-files", false)?,
        &change.path,
        false,
    )?;
    if staged.as_ref() != Some(&expected) || content(root, &expected)?.as_slice() != partial {
        return Err(io::Error::other("局部取消暂存结果与批准内容不符"));
    }
    Ok(())
}

/// 在由原始索引复制出的独占临时文件上应用确认过的选择，不接受来自调用方的补丁文本。
pub fn stage(root: &Path, index: &Path, change: &Change, partial: Option<&[u8]>) -> io::Result<()> {
    if !work_path(&change.path) || change.previous.as_ref().is_some_and(|p| !work_path(p)) {
        return Err(io::Error::other("暂存路径越界"));
    }
    check_filters(root)?;
    let before = entries(root, Some(index))?;
    let mut cmd = command(
        root,
        &[
            "-c",
            "core.splitIndex=false",
            "-c",
            "core.untrackedCache=false",
        ],
    );
    cmd.env("GIT_INDEX_FILE", index);
    let expected = if let Some(bytes) = partial {
        let item = blob(root, &change.path, None)?
            .filter(|b| matches!(b.mode.as_str(), "100644" | "100755"))
            .ok_or_else(|| io::Error::other("请核对原始索引模式"))?;
        let id = write_blob(root, bytes)?;
        cmd.args(["update-index", "--cacheinfo", &item.mode, id.as_str()])
            .arg(&change.path);
        Some(Blob { oid: id, ..item })
    } else {
        cmd.args(["add", "--all", "--"])
            .args(change.previous.iter())
            .arg(&change.path);
        None
    };
    capture(cmd, "临时暂存", false)?;
    let after = entries(root, Some(index))?;
    if before == after || untouched(&before, change)? != untouched(&after, change)? {
        return Err(io::Error::other("暂存无变化或影响了未选文件，原索引已保留"));
    }
    if let Some(item) = expected {
        let mut cmd = command(root, &["ls-files", "--stage", "-z", "--"]);
        cmd.env("GIT_INDEX_FILE", index).arg(&change.path);
        let staged = entry(&capture(cmd, "ls-files", false)?, &change.path, false)?;
        if staged.as_ref() != Some(&item) || partial != Some(content(root, &item)?.as_slice()) {
            return Err(io::Error::other("局部暂存结果与批准内容不符"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::history::Side;

    /// 阶段、路径及对象种类严格解码，不将未合并索引当作零阶段。
    #[test]
    fn index_parser_requires_one_exact_stage_zero() -> io::Result<()> {
        let oid = "1".repeat(40);
        let path = Path::new("a\tb");
        let line = format!("100644 {oid} 0\ta\tb\0");
        let item =
            entry(line.as_bytes(), path, false)?.ok_or_else(|| io::Error::other("没有条目"))?;
        assert_eq!(item.oid.as_str(), oid);
        assert!(entry(line.replace(" 0\t", " 2\t").as_bytes(), path, false).is_err());
        assert!(entry(line.repeat(2).as_bytes(), path, false).is_err());
        assert!(entry(line.as_bytes(), Path::new("a"), false).is_err());
        assert!(entry(format!("100644 blob {oid}\ta\tb\0").as_bytes(), path, true)?.is_some());
        Ok(())
    }

    /// 删除和新增冲突可能缺一侧。重复、错路径与零阶段不能被当作冲突版本。
    #[test]
    fn conflict_stages_allow_missing_sides_only() -> io::Result<()> {
        let id = "a".repeat(40);
        let file = Path::new("a\tb");
        let data = format!("100644 {id} 1\ta\tb\x00100644 {id} 3\ta\tb\0");
        let stages = parse_unmerged(data.as_bytes(), file)?;
        assert!(stages[0].is_some() && stages[1].is_none() && stages[2].is_some());
        assert!(parse_unmerged(data.repeat(2).as_bytes(), file).is_err());
        assert!(parse_unmerged(data.as_bytes(), Path::new("a")).is_err());
        assert!(parse_unmerged(data.replace(" 1\t", " 0\t").as_bytes(), file).is_err());
        Ok(())
    }

    /// 不相关条目按原始内容校验，路径前缀相同也不能漏过。
    #[test]
    fn comparison_excludes_only_the_exact_change() -> io::Result<()> {
        let c = Change {
            side: Side::Working,
            code: 'M',
            path: "a".into(),
            previous: None,
        };
        let old = untouched(b"0\ta\0b\ta.ext\0", &c)?;
        assert_eq!(old, untouched(b"1\ta\0b\ta.ext\0", &c)?);
        assert_ne!(old, untouched(b"1\ta\0c\ta.ext\0", &c)?);
        assert!(untouched(b"invalid\0", &c).is_err());
        Ok(())
    }

    #[test]
    fn read_blobs_batch_handles_normal_missing_oversize_and_binary() -> io::Result<()> {
        use std::process::Command;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gitspace-batch-blob-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = Command::new("git").current_dir(&root).args(args).output()?;
                if !out.status.success() {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            let _ = run_git(&["init", "-b", "main"])?;
            let bin_bytes: Vec<u8> = vec![0, 1, 2, b'\n', 255, 0, 42];
            std::fs::write(root.join("small.txt"), b"hello batch\n")?;
            std::fs::write(root.join("bin.dat"), &bin_bytes)?;
            std::fs::write(root.join("big.txt"), vec![b'x'; 2048])?;
            let small_oid = Oid::parse(&run_git(&["hash-object", "-w", "small.txt"])?)
                .ok_or_else(|| io::Error::other("bad small oid"))?;
            let bin_oid = Oid::parse(&run_git(&["hash-object", "-w", "bin.dat"])?)
                .ok_or_else(|| io::Error::other("bad bin oid"))?;
            let big_oid = Oid::parse(&run_git(&["hash-object", "-w", "big.txt"])?)
                .ok_or_else(|| io::Error::other("bad big oid"))?;
            let missing_oid =
                Oid::parse(&"f".repeat(40)).ok_or_else(|| io::Error::other("bad missing oid"))?;

            let out = read_blobs_batch(
                &root,
                &[&small_oid, &missing_oid, &big_oid, &bin_oid],
                1024,
                None,
            )?;
            assert_eq!(out.len(), 4);
            assert_eq!(out[0].as_deref(), Some(&b"hello batch\n"[..]));
            assert_eq!(out[1], None);
            assert_eq!(out[2], None);
            assert_eq!(out[3].as_deref(), Some(bin_bytes.as_slice()));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        res
    }
}
