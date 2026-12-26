//! 只操作已核对的本地分支、索引和检出。交付不包含推送、部署和分支删除。
use super::{
    history::{ancestor, range, read_status, run},
    inspect, output_line, query,
    review::blob,
    trees::{resolve, safe_command},
};
use gitspace_domain::{
    Head,
    delivery::{Candidate, Choice, Command, Destination, Triple},
    history::{Oid, Side, work_path},
    policy::branch_name,
};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

/// 对象只接受完整 OID。
fn parse(s: &str) -> io::Result<Oid> {
    Oid::parse(s).ok_or_else(|| io::Error::other("对象无法解析，请检查提交范围"))
}

/// 从建树时的实际基线向前追踪，绝不引入基线自身已有的模板历史。
pub fn candidates(root: &Path, base: &Oid, head: &Oid) -> io::Result<Vec<Candidate>> {
    if base == head {
        return Ok(vec![]);
    }
    if !ancestor(root, base, head)? {
        return Err(io::Error::other("任务历史不再包含原有基线，请人工对账"));
    }
    let bytes = run(
        root,
        &[
            "log",
            "--no-decorate",
            "--max-count=257",
            "--reverse",
            "--topo-order",
            "--format=%H%x00%P%x00%B",
            "-z",
            head.as_str(),
            "--not",
            base.as_str(),
            "--",
        ],
        &[],
        false,
    )?;
    let mut out = vec![];
    let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    let mut parts = text
        .strip_suffix('\0')
        .ok_or_else(|| io::Error::other("候选为空或输出截断"))?
        .split('\0');
    while let Some(id) = parts.next() {
        if out.len() >= 256 {
            return Err(io::Error::other("候选超过 256 笔，请先缩小交付边界"));
        }
        let oid = parse(id)?;
        let parent = parts.next().and_then(Oid::parse);
        let message = parts
            .next()
            .ok_or_else(|| io::Error::other("候选消息缺失"))?
            .trim_end()
            .to_string();
        if message.len() > 16384 {
            return Err(io::Error::other("提交说明超过 16 KiB，须人工核对"));
        }
        let mut paths = BTreeSet::new();
        if parent.is_some() {
            for c in range(
                root,
                Side::Commit {
                    parent: parent.clone(),
                    oid: oid.clone(),
                },
            )? {
                paths.insert(c.path);
                paths.extend(c.previous);
            }
        }
        out.push(Candidate {
            oid,
            parent,
            message,
            paths,
        })
    }
    Ok(out)
}

/// 仅根据本地已知远端引用排除已共享对象。仍需用户确认从未发布。
pub fn known_shared(root: &Path, id: &Oid) -> io::Result<bool> {
    Ok(!run(
        root,
        &[
            "for-each-ref",
            "--count=1",
            "--format=%(objectname)",
            "--contains",
            id.as_str(),
            "refs/remotes/",
            "refs/tags/",
        ],
        &[],
        false,
    )?
    .is_empty())
}

/// 已忽略材料不会被普通 status 列出，不能在清理时静默丢失。
pub fn has_ignored(root: &Path) -> io::Result<bool> {
    Ok(!run(
        root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
        &[],
        false,
    )?
    .is_empty())
}

/// 精确检查指定提交改动的文件是否与本地未跟踪且被忽略的现有路径发生碰撞（不误报 `target/`、`node_modules/` 等无关目录）。
pub fn commit_collides_with_ignored(root: &Path, oid: &Oid) -> io::Result<Vec<PathBuf>> {
    let changed_raw = run(
        root,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            oid.as_str(),
            "--",
        ],
        &[],
        false,
    )?;
    let mut changed = Vec::new();
    for item in changed_raw.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        if let Ok(p) = super::decode_path(item)
            && work_path(&p)
        {
            changed.push(p);
        }
    }
    if changed.is_empty() {
        return Ok(vec![]);
    }
    let mut collisions = Vec::new();
    for chunk in changed.chunks(200) {
        let refs: Vec<&Path> = chunk.iter().map(PathBuf::as_path).collect();
        let raw = run(
            root,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
            ],
            &refs,
            false,
        )?;
        for item in raw.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            if let Ok(p) = super::decode_path(item) {
                collisions.push(p);
            }
        }
    }
    Ok(collisions)
}

/// 精确检查执行 `reset --hard <target>` 时目标树是否与本地未跟踪且被忽略的现有路径发生碰撞（不误报无关忽略目录）。
pub fn reset_collides_with_ignored(root: &Path, target: &Oid) -> io::Result<Vec<PathBuf>> {
    let has_head = query(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?
        .status
        .success();
    let changed_raw = if has_head {
        run(
            root,
            &["diff", "--name-only", "-z", "HEAD", target.as_str(), "--"],
            &[],
            false,
        )?
    } else {
        run(
            root,
            &["ls-tree", "-r", "--name-only", "-z", target.as_str()],
            &[],
            false,
        )?
    };
    let mut changed = Vec::new();
    for item in changed_raw.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        if let Ok(p) = super::decode_path(item)
            && work_path(&p)
        {
            changed.push(p);
        }
    }
    if changed.is_empty() {
        return Ok(vec![]);
    }
    let mut collisions = Vec::new();
    for chunk in changed.chunks(200) {
        let refs: Vec<&Path> = chunk.iter().map(PathBuf::as_path).collect();
        let raw = run(
            root,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
            ],
            &refs,
            false,
        )?;
        for item in raw.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            if let Ok(p) = super::decode_path(item) {
                collisions.push(p);
            }
        }
    }
    Ok(collisions)
}

/// 冲突三方保留真实对象名。缺失、非文本和超长内容区分展示。
fn triple(root: &Path, path: &Path) -> io::Result<Triple> {
    let bytes = run(
        root,
        &["ls-files", "--unmerged", "-z", "--"],
        &[path],
        false,
    )?;
    let mut slots: [Option<Oid>; 3] = [None, None, None];
    for row in bytes.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        let invalid = || io::Error::other("未合并索引条目异常");
        let mut parts = row.splitn(2, |b| *b == b'\t');
        let fields = std::str::from_utf8(parts.next().ok_or_else(invalid)?)
            .map_err(io::Error::other)?
            .split(' ')
            .collect::<Vec<_>>();
        if super::decode_path(parts.next().ok_or_else(invalid)?)? != path {
            return Err(invalid());
        }
        let [_mode, id, stage] = fields.as_slice() else {
            return Err(invalid());
        };
        let at = match *stage {
            "1" => 0,
            "2" => 1,
            "3" => 2,
            _ => return Err(invalid()),
        };
        slots[at] = Some(parse(id)?);
    }
    let mut oids = Vec::with_capacity(3);
    let mut slot_indices = [None, None, None];
    for (at, oid_opt) in slots.iter().enumerate() {
        if let Some(oid) = oid_opt {
            slot_indices[at] = Some(oids.len());
            oids.push(oid);
        }
    }
    let batch = if oids.is_empty() {
        Vec::new()
    } else {
        super::review::read_blobs_batch(root, &oids, 65536, None)?
    };
    let mut sides = [None, None, None];
    for at in 0..3 {
        if let (Some(oid), Some(idx)) = (slots[at].take(), slot_indices[at]) {
            let text = match batch.get(idx).and_then(|v| v.as_ref()) {
                Some(raw) => match std::str::from_utf8(raw) {
                    Ok(t) if !t.contains('\0') && t.len() <= 65536 => t.to_owned(),
                    _ => "二进制或超过 64 KiB，按整项复核".into(),
                },
                None => "二进制或超过 64 KiB，按整项复核".into(),
            };
            sides[at] = Some((oid, text));
        }
    }
    Ok(Triple {
        path: path.into(),
        sides,
    })
}

/// 目标分支只能在明确的主目录上优选，不隐式切换或占用其他任务树。
pub fn destination(root: &Path, branch: &str, items: &[Candidate]) -> io::Result<Destination> {
    if !branch_name(branch) {
        return Err(io::Error::other("目标分支名无效"));
    }
    let state = inspect(root)?;
    let reference = format!("refs/heads/{branch}");
    let check = query(root, &["show-ref", "--verify", "--quiet", &reference])?;
    if check.status.code() == Some(1) {
        return Ok(Destination::default());
    }
    if !check.status.success() {
        return Err(io::Error::other("目标引用状态未知"));
    }
    let tip = resolve(root, branch)?;
    let mut dest = Destination {
        tip: Some(tip.clone()),
        mounted: state.head == Head::Branch(branch.to_owned()),
        occupied: state
            .occupied
            .iter()
            .any(|o| o.head.as_ref() == Some(&Head::Branch(branch.to_owned()))),
        ..Destination::default()
    };
    for source in items {
        if ancestor(root, &source.oid, &tip)? {
            dest.contains.insert(source.oid.clone());
        }
        // 可达仍可能已被回退。对每个受影响路径核对最终对象和文件模式。
        let mut exact = !source.paths.is_empty();
        for file in &source.paths {
            if blob(root, file, Some(&source.oid))? != blob(root, file, Some(&tip))? {
                exact = false;
                break;
            }
        }
        if exact {
            dest.exact.insert(source.oid.clone());
        }
    }
    if dest.mounted {
        let status = read_status(root, &state.common_dir)?;
        dest.operation = status.operation;
        dest.changes = status.changes;
        if status.operation_kind == Some(gitspace_domain::history::GitOperationKind::CherryPick) {
            let oid = parse(output_line(&run(
                root,
                &["rev-parse", "--verify", "CHERRY_PICK_HEAD"],
                &[],
                false,
            )?)?)?;
            for c in dest.changes.iter().filter(|c| c.side == Side::Conflict) {
                dest.conflicts.push(triple(root, &c.path)?);
            }
            dest.picking = Some(oid);
        }
    }
    Ok(dest)
}

/// 读取实际仓钩子位置（已持有 `common_dir` 时避免额外探查）。未指定路径时返回 `common_dir/hooks`。
pub fn hooks_with_common(root: &Path, common_dir: &Path) -> io::Result<PathBuf> {
    let output = query(
        root,
        &[
            "config",
            "--local",
            "--includes",
            "--path",
            "--get",
            "core.hooksPath",
        ],
    )?;
    if output.status.code() == Some(1) {
        return Ok(common_dir.join("hooks"));
    }
    if !output.status.success() {
        return Err(io::Error::other("无法核对提交钩子"));
    }
    let path = PathBuf::from(output_line(&output.stdout)?);
    if path.as_os_str().is_empty() {
        return Err(io::Error::other("仓库钩子目录为空"));
    }
    Ok(root.join(path))
}

/// 读取实际仓钩子位置。未指定路径时恢复仓默认目录，仅在用户批准执行提交阶段启用。
pub fn hooks(root: &Path) -> io::Result<PathBuf> {
    let output = query(
        root,
        &[
            "config",
            "--local",
            "--includes",
            "--path",
            "--get",
            "core.hooksPath",
        ],
    )?;
    if output.status.code() == Some(1) {
        let common = query(
            root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if !common.status.success() {
            return Err(io::Error::other("无法核对 Git 公共目录，请检查仓库权限"));
        }
        return Ok(
            super::parse_path(common.stdout.strip_suffix(b"\n").unwrap_or(&common.stdout))?
                .join("hooks"),
        );
    }
    if !output.status.success() {
        return Err(io::Error::other("无法核对提交钩子"));
    }
    let path = PathBuf::from(output_line(&output.stdout)?);
    if path.as_os_str().is_empty() {
        return Err(io::Error::other("仓库钩子目录为空"));
    }
    Ok(root.join(path))
}

/// 单仓写操作与钩子专用的受控命令：按需恢复用户全局 Git 配置、基础运行时变量与安全工具链 `PATH`。
pub(crate) fn checked_command_with_path(
    root: &Path,
    enable_hooks: bool,
    allow_global_config: bool,
    extra_path: Option<&str>,
) -> io::Result<std::process::Command> {
    let mut cmd = safe_command(root, &[])?;
    if allow_global_config {
        cmd.env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_NOSYSTEM");
        for key in [
            "HOME",
            "USER",
            "LOGNAME",
            "TMPDIR",
            "SSH_AUTH_SOCK",
            "XDG_CONFIG_HOME",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
        ] {
            if let Some(val) = std::env::var_os(key)
                && !val.is_empty()
            {
                cmd.env(key, val);
            }
        }
    }
    super::apply_safe_path(&mut cmd, root, extra_path);
    if enable_hooks {
        let path = hooks(root)?;
        let path = path
            .to_str()
            .ok_or_else(|| io::Error::other("钩子路径编码异常"))?;
        cmd.args([
            "-c",
            &format!("core.hooksPath={path}"),
            "-c",
            "core.editor=true",
        ]);
        // 不在要求签名的仓里自动降级成无签名提交。
        let sign = query(
            root,
            &[
                "config",
                "--local",
                "--includes",
                "--bool",
                "--get",
                "commit.gpgSign",
            ],
        )?;
        if sign.status.code() != Some(1) && (!sign.status.success() || sign.stdout != b"false\n") {
            return Err(io::Error::other(
                "仓库要求签名或签名配置异常，请在外部签名并对账",
            ));
        }
    }
    Ok(cmd)
}

/// 执行已审批动作，不给编辑器、网络协议或命令行插值留入口；失败时回传脱敏错误摘要。
fn execute(
    root: &Path,
    args: &[&str],
    paths: &[&Path],
    message: Option<&str>,
    enable_hooks: bool,
) -> io::Result<()> {
    execute_with_env(root, args, paths, message, enable_hooks, false, None)
}

/// 执行已审批动作（可选恢复用户全局配置与安全工具链 `PATH`）。
fn execute_with_env(
    root: &Path,
    args: &[&str],
    paths: &[&Path],
    message: Option<&str>,
    enable_hooks: bool,
    allow_global_config: bool,
    extra_path: Option<&str>,
) -> io::Result<()> {
    if paths.iter().any(|p| !work_path(p)) {
        return Err(io::Error::other("交付路径越界"));
    }
    let mut cmd = checked_command_with_path(root, enable_hooks, allow_global_config, extra_path)?;
    cmd.args(args).args(paths);
    let output = super::run_child_captured(
        cmd,
        "执行交付 Git 操作",
        super::DEFAULT_MAX_OUTPUT,
        super::LOCAL_WRITE_TIMEOUT,
        None,
        message.map(str::as_bytes),
    )?;
    if !output.status.success() {
        return Err(io::Error::other(super::format_git_failure(
            "Git 操作",
            output.status,
            &output.stderr,
            &output.stdout,
        )));
    }
    Ok(())
}

/// 单仓提交当前索引（带用户全局配置与安全工具链 `PATH`，兼容 `.husky` / `lint-staged` / `commitlint`）。
pub(crate) fn commit_index_with_path(
    root: &Path,
    message: &str,
    extra_path: Option<&str>,
) -> io::Result<()> {
    execute_with_env(
        root,
        &["commit", "--file=-"],
        &[],
        Some(message),
        true,
        true,
        extra_path,
    )
}

/// 修补尚未推送的末次提交（带用户全局配置与安全工具链 `PATH`）。
pub(crate) fn amend_commit_with_path(
    root: &Path,
    message: &str,
    extra_path: Option<&str>,
) -> io::Result<()> {
    if message.len() > 4096 || message.chars().any(|c| c.is_control() && c != '\n') {
        return Err(io::Error::other("提交说明不能包含控制字符且最多 4096 字节"));
    }
    if message.trim().is_empty() {
        execute_with_env(
            root,
            &["commit", "--amend", "--no-edit"],
            &[],
            None,
            true,
            true,
            extra_path,
        )
    } else {
        execute_with_env(
            root,
            &["commit", "--amend", "--file=-"],
            &[],
            Some(message),
            true,
            true,
            extra_path,
        )
    }
}

/// 已核准的任务树动作，最后核对批准对象、索引与实际工作目录。
pub fn on_task(root: &Path, branch: &str, head: &Oid, action: &Command) -> io::Result<()> {
    let (git, _, actual) = super::trees::linked(root, branch)?;
    let status = read_status(root, &git)?;
    if &actual != head
        || status.operation.is_some()
        || status.changes.iter().any(|c| c.side != Side::Index)
    {
        return Err(io::Error::other("任务分支、操作或未暂存文件已改变"));
    }
    match action {
        Command::Commit(_, message, paths) if !paths.is_empty() => {
            let paths = paths.iter().map(PathBuf::as_path).collect::<Vec<_>>();
            execute(
                root,
                &["commit", "--only", "--file=-", "--"],
                &paths,
                Some(message),
                true,
            )
        }
        Command::Undo(parent) if status.changes.is_empty() && !known_shared(root, head)? => {
            let actual = run(
                root,
                &["show", "-s", "--format=%P", head.as_str(), "--"],
                &[],
                false,
            )?;
            if parse(output_line(&actual)?)? != *parent {
                return Err(io::Error::other("非预期的父节点"));
            }
            // CAS 移动当前分支即软撤回，索引与工作文件均不重写。
            execute(
                root,
                &[
                    "update-ref",
                    "-m",
                    "GitSpace soft undo",
                    &format!("refs/heads/{branch}"),
                    parent.as_str(),
                    head.as_str(),
                ],
                &[],
                None,
                false,
            )
        }
        _ => Err(io::Error::other("任务动作不适用，请重新预览")),
    }
}

/// 新建引用只接受完整起点，不切换主仓或覆盖现有分支。
pub fn create(root: &Path, name: &str, base: &Oid) -> io::Result<()> {
    if !branch_name(name) || destination(root, name, &[])?.tip.is_some() {
        return Err(io::Error::other("分支名无效或已占用"));
    }
    execute(
        root,
        &["branch", "--no-track", "--", name, base.as_str()],
        &[],
        None,
        false,
    )?;
    if resolve(root, name)? != *base {
        return Err(io::Error::other("新发布线起点未能核实"));
    }
    Ok(())
}

/// 只对当前检出的原目标操作。失败有 CHERRY_PICK_HEAD 时返回实际冲突，不自动中止或重放。
pub fn on_target(root: &Path, action: &Command, before: &Oid) -> io::Result<Destination> {
    let (name, source) = match action {
        Command::Pick(name, id)
        | Command::Resolve(name, id, ..)
        | Command::Continue(name, id)
        | Command::Abort(name, id) => (name, id),
        _ => return Err(io::Error::other("并非优选操作")),
    };
    let d = destination(root, name, &[])?;
    if !d.mounted || d.occupied || d.tip.as_ref() != Some(before) {
        return Err(io::Error::other("目标检出位置或引用已变"));
    }
    if matches!(action, Command::Pick(..)) {
        if d.operation.is_some() || !d.changes.is_empty() {
            return Err(io::Error::other("优选须使用干净目标"));
        }
    } else if d.picking.as_ref() != Some(source) {
        return Err(io::Error::other("当前 Git 操作不属于本次优选"));
    }
    let result = match action {
        Command::Pick(..) => execute(
            root,
            &["cherry-pick", "-x", source.as_str()],
            &[],
            None,
            true,
        ),
        Command::Continue(..) if d.conflicts.is_empty() => {
            execute(root, &["cherry-pick", "--continue"], &[], None, true)
        }
        Command::Abort(..) => execute(root, &["cherry-pick", "--abort"], &[], None, false),
        Command::Resolve(_, _, path, choice) => {
            let conflict = d
                .conflicts
                .iter()
                .find(|c| c.path == *path)
                .ok_or_else(|| io::Error::other("冲突路径已改变"))?;
            let stage = || execute(root, &["add", "--all", "--"], &[path], None, false);
            match choice {
                Choice::Edited => stage(),
                Choice::Ours | Choice::Theirs => {
                    let (index, flag) = if *choice == Choice::Ours {
                        (1, "--ours")
                    } else {
                        (2, "--theirs")
                    };
                    if conflict.sides[index].is_none() {
                        execute(root, &["rm", "--"], &[path], None, false)
                    } else {
                        execute(root, &["checkout", flag, "--"], &[path], None, false)?;
                        stage()
                    }
                }
            }
        }
        _ => return Err(io::Error::other("仍有未合并文件")),
    };
    let after = destination(root, name, &[])?;
    if !(matches!(action, Command::Pick(..))
        && after.picking.as_ref() == Some(source)
        && !after.conflicts.is_empty())
    {
        result?;
    }
    Ok(after)
}

/// 仅移除已登记的、无本地材料的干净任务检出。Git 拒绝时不强制、不清目录。
pub fn remove(primary: &Path, root: &Path, branch: &str, head: &Oid) -> io::Result<()> {
    let (git, common, id) = super::trees::linked(root, branch)?;
    let state = inspect(primary)?;
    let status = read_status(root, &git)?;
    if common != state.common_dir
        || id != *head
        || !root.is_absolute()
        || root == primary
        || status.operation.is_some()
        || !status.changes.is_empty()
        || has_ignored(root)?
        || !state
            .occupied
            .iter()
            .any(|t| t.path == root && t.head == Some(Head::Branch(branch.to_owned())))
    {
        return Err(io::Error::other(
            "注册变化、目录有材料或存在未完成操作，保留任务树",
        ));
    }
    let mut cmd = safe_command(primary, &["worktree", "remove", "--"])?;
    cmd.arg(root);
    let out = super::run_child_captured(
        cmd,
        "worktree remove",
        1024 * 1024,
        super::LOCAL_WRITE_TIMEOUT,
        None,
        None,
    )?;
    let status = out.status;
    if !status.success()
        || root.try_exists()?
        || resolve(primary, branch)? != *head
        || inspect(primary)?.occupied.iter().any(|o| o.path == root)
    {
        return Err(io::Error::other("无法证实已删树并保留原分支，未强制清理"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_collides_with_ignored_ignores_unrelated_and_catches_overlap() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gitspace-reset-ignored-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "Tester")
                    .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                    .env("GIT_COMMITTER_NAME", "Tester")
                    .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            let _ = run_git(&["init", "-b", "main"])?;
            std::fs::write(root.join(".gitignore"), "target/\nsecret.cfg\n")?;
            std::fs::write(root.join("app.txt"), "v1\n")?;
            let _ = run_git(&["add", "."])?;
            let _ = run_git(&["commit", "-m", "v1"])?;
            let v1 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad v1 oid"))?;

            std::fs::write(root.join("secret.cfg"), "tracked-in-target\n")?;
            let _ = run_git(&["add", "-f", "secret.cfg"])?;
            let _ = run_git(&["commit", "-m", "track secret"])?;
            let v_collide = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad v_collide oid"))?;

            // 回到 v1 并在工作区留下无关 target/ 和与 v_collide 冲突的 secret.cfg
            let _ = run_git(&["reset", "--hard", v1.as_str()])?;
            std::fs::create_dir_all(root.join("target"))?;
            std::fs::write(root.join("target/build.log"), "ok\n")?;
            std::fs::write(root.join("secret.cfg"), "local-secret\n")?;

            // 仅 target/ 存在时重置回 v1 无碰撞
            assert!(reset_collides_with_ignored(&root, &v1)?.is_empty());
            // 重置到追踪了 secret.cfg 的 v_collide 时必须精准拦截
            let collisions = reset_collides_with_ignored(&root, &v_collide)?;
            assert_eq!(collisions, vec![PathBuf::from("secret.cfg")]);
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        res
    }

    #[test]
    fn candidates_short_circuits_equal_base_and_rejects_unrelated_base() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gitspace-candidates-edge-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root)?;
        let res = (|| -> io::Result<()> {
            let run_git = |args: &[&str]| -> io::Result<String> {
                let out = std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "Tester")
                    .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                    .env("GIT_COMMITTER_NAME", "Tester")
                    .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            };
            let _ = run_git(&["init", "-b", "main"])?;
            std::fs::write(root.join("a.txt"), "1\n")?;
            let _ = run_git(&["add", "."])?;
            let _ = run_git(&["commit", "-m", "c1"])?;
            let c1 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad c1 oid"))?;
            assert!(candidates(&root, &c1, &c1)?.is_empty());
            assert!(!known_shared(&root, &c1)?);

            std::fs::write(root.join("a.txt"), "2\n")?;
            let _ = run_git(&["add", "."])?;
            let _ = run_git(&["commit", "-m", "c2"])?;
            let c2 = Oid::parse(&run_git(&["rev-parse", "HEAD"])?)
                .ok_or_else(|| io::Error::other("bad c2 oid"))?;
            // 反向传入（base 为新提交，head 为旧提交）不是祖先，必须拒绝。
            assert!(candidates(&root, &c2, &c1).is_err());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        res
    }
}
