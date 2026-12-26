//! 基于独立影子裸库（Shadow Bare Git Store）的 AI 编码检查点引擎。
//!
//! 关键不变量：
//! - 绝不向业务仓库 `.git/` 写入任何对象、引用或锁文件，也不修改 `HEAD`、业务分支与真实 `.git/index`。
//! - 所有检查点对象写入调用方指定的独立 `shadow_git_dir`，配合持久化 `shadow_index` 保持热 stat 缓存。
//! - 排除规则复用 `gitspace_domain::checkpoints::CheckpointExclusion`，避免误排除含 `password`/`token` 的正常源码。
//! - 对比检查点与当前工作树使用 `TempDir` 临时索引，严格只读且零影子库写入。

use super::{
    CancelToken, DEFAULT_MAX_OUTPUT, LOCAL_WRITE_TIMEOUT, READ_TIMEOUT, command, decode_path,
    format_git_failure, run_child_captured,
};
use gitspace_domain::{
    checkpoints::{CheckpointExclusion, MAX_EXCLUDED_PATHS, SECRET_SCAN_PREFIX_BYTES},
    history::{Change, Oid, Side, work_path},
};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// 单个检出路径在一次 `git add` 调用中的分片上限（防止命令行长度超限）。
const ADD_CHUNK_SIZE: usize = 200;

/// 影子库单次快照拍摄结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedSnapshot {
    /// 影子裸库中的不可变检查点提交对象号（当 `reused_tree == true` 且存在父提交时复用父提交）。
    pub commit_oid: Oid,
    /// 影子裸库中的不可变检查点树对象号。
    pub tree_oid: Oid,
    /// 若树对象与父检查点完全一致则复用，不产生冗余提交。
    pub reused_tree: bool,
    /// 因敏感规则、体积上限或不支持类型被排除的相对路径（上限 `MAX_EXCLUDED_PATHS`）。
    pub excluded_paths: Vec<String>,
}

/// 影子裸库或工作树单文件两侧原始内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointSides {
    /// 左侧原始字节。
    pub left: Vec<u8>,
    /// 右侧原始字节。
    pub right: Vec<u8>,
    /// 任一侧是否超出对比体积上限（避免被误显示为空文件）。
    pub oversize: bool,
    /// 任一侧超限或为二进制时的降级摘要。
    pub fallback: String,
}

enum BlobRead {
    Missing,
    Bytes(Vec<u8>),
    Oversize,
}

/// 构建指向独立影子裸库与业务工作树的隔离 Git 命令。
fn shadow_command(work_tree: Option<&Path>, shadow_git_dir: &Path, args: &[&str]) -> Command {
    let mut git = Command::new("git");
    git.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        let safe = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute() && work_tree.is_none_or(|wt| !dir.starts_with(wt)));
        if let Ok(joined) = std::env::join_paths(safe)
            && !joined.is_empty()
        {
            git.env("PATH", joined);
        }
    }
    if let Some(wt) = work_tree {
        git.current_dir(wt);
    }
    git.env("GIT_TERMINAL_PROMPT", "0")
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
            "core.splitIndex=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            },
        ])
        .arg(format!("--git-dir={}", shadow_git_dir.display()));
    if let Some(wt) = work_tree {
        git.arg(format!("--work-tree={}", wt.display()));
    }
    git.args(args).stdin(Stdio::null());
    git
}

/// 初始化或确认独立影子裸库存在（禁用自动 GC）。
pub fn ensure_shadow_store(shadow_git_dir: &Path) -> io::Result<()> {
    if shadow_git_dir.join("HEAD").is_file() {
        return Ok(());
    }
    fs::create_dir_all(shadow_git_dir)?;
    let mut cmd = Command::new("git");
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        let safe = std::env::split_paths(&path).filter(|d| d.is_absolute());
        if let Ok(joined) = std::env::join_paths(safe)
            && !joined.is_empty()
        {
            cmd.env("PATH", joined);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("LC_ALL", "C")
        .args(["init", "--bare", "--quiet"])
        .arg(shadow_git_dir)
        .stdin(Stdio::null());
    let out = run_child_captured(
        cmd,
        "初始化检查点影子库",
        DEFAULT_MAX_OUTPUT,
        LOCAL_WRITE_TIMEOUT,
        None,
        None,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "初始化检查点影子库",
            out.status,
            &out.stderr,
            &out.stdout,
        )));
    }
    let cfg = shadow_command(None, shadow_git_dir, &["config", "gc.auto", "0"]);
    let _ = run_child_captured(cfg, "关闭影子库自动 GC", 4096, READ_TIMEOUT, None, None);
    Ok(())
}

/// 从真实工作树只读枚举受跟踪及未忽略未跟踪路径，按敏感规则与大小过滤（绝不改写业务 `.git`）。
fn collect_approved_paths(
    work_tree: &Path,
    max_file_bytes: u64,
    cancel: Option<&CancelToken>,
) -> io::Result<(Vec<PathBuf>, Vec<String>)> {
    let cmd = command(
        work_tree,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    );
    let out = run_child_captured(
        cmd,
        "枚举检查点文件",
        DEFAULT_MAX_OUTPUT,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "枚举检查点文件",
            out.status,
            &out.stderr,
            &out.stdout,
        )));
    }
    let mut seen = BTreeSet::new();
    let mut excluded = Vec::new();
    let mut push_excluded = |p: &Path| {
        if excluded.len() < MAX_EXCLUDED_PATHS {
            let label = p.to_string_lossy().into_owned();
            if !excluded.contains(&label) {
                excluded.push(label);
            }
        }
    };
    let canonical_root = work_tree.canonicalize()?;
    for raw in out.stdout.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel = decode_path(raw)?;
        if !work_path(&rel) {
            push_excluded(&rel);
            continue;
        }
        if CheckpointExclusion::is_sensitive_path(&rel) {
            push_excluded(&rel);
            continue;
        }
        let full = work_tree.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            // 已删除的 tracked 文件跳过；从影子索引移除即可体现删除。
            continue;
        };
        if meta.is_dir() {
            // 嵌套仓库/子模块目录不递归复制。
            continue;
        }
        if meta.file_type().is_symlink() {
            let Ok(target) = fs::canonicalize(&full) else {
                push_excluded(&rel);
                continue;
            };
            if !target.starts_with(&canonical_root) {
                push_excluded(&rel);
                continue;
            }
            // 不跟随软链捕获真实目标内容，避免越权或大文件泄漏。
            push_excluded(&rel);
            continue;
        }
        if !meta.is_file() {
            push_excluded(&rel);
            continue;
        }
        if meta.len() > max_file_bytes {
            push_excluded(&rel);
            continue;
        }
        if let Ok(mut file) = fs::File::open(&full) {
            let mut prefix = Vec::with_capacity(SECRET_SCAN_PREFIX_BYTES.min(meta.len() as usize));
            if file
                .by_ref()
                .take(SECRET_SCAN_PREFIX_BYTES as u64)
                .read_to_end(&mut prefix)
                .is_ok()
                && CheckpointExclusion::has_high_precision_secret(&prefix)
            {
                push_excluded(&rel);
                continue;
            }
        }
        seen.insert(rel);
    }
    Ok((seen.into_iter().collect(), excluded))
}

/// 将当前工作树快照写入独立影子裸库（保留 `shadow_index` 热 stat 缓存）。
#[allow(clippy::too_many_arguments)]
pub fn capture_worktree_snapshot(
    work_tree: &Path,
    shadow_git_dir: &Path,
    shadow_index: &Path,
    worktree_ref_name: &str,
    parent_commit: Option<&Oid>,
    prev_tree_oid: Option<&Oid>,
    message: &str,
    timestamp_rfc3339: &str,
    max_file_bytes: u64,
    cancel: Option<&CancelToken>,
) -> io::Result<CapturedSnapshot> {
    ensure_shadow_store(shadow_git_dir)?;
    if let Some(parent_dir) = shadow_index.parent() {
        fs::create_dir_all(parent_dir)?;
    }
    let (approved, excluded_paths) = collect_approved_paths(work_tree, max_file_bytes, cancel)?;
    let approved_set: BTreeSet<&Path> = approved.iter().map(PathBuf::as_path).collect();

    // 若影子索引已存在，先剔除已删除或新被排除的路径，避免残留旧条目。
    let had_index = shadow_index.is_file();
    if had_index {
        let mut ls_cmd = shadow_command(
            Some(work_tree),
            shadow_git_dir,
            &["ls-files", "--cached", "-z"],
        );
        ls_cmd.env("GIT_INDEX_FILE", shadow_index);
        let ls_out = run_child_captured(
            ls_cmd,
            "读取检查点影子索引",
            DEFAULT_MAX_OUTPUT,
            READ_TIMEOUT,
            cancel,
            None,
        )?;
        if ls_out.status.success() {
            let mut to_remove = Vec::new();
            for raw in ls_out.stdout.split(|b| *b == 0) {
                if raw.is_empty() {
                    continue;
                }
                let p = decode_path(raw)?;
                if !approved_set.contains(p.as_path()) {
                    to_remove.extend_from_slice(raw);
                    to_remove.push(0);
                }
            }
            if !to_remove.is_empty() {
                let mut rm_cmd = shadow_command(
                    Some(work_tree),
                    shadow_git_dir,
                    &["update-index", "--force-remove", "-z", "--stdin"],
                );
                rm_cmd
                    .env("GIT_INDEX_FILE", shadow_index)
                    .stdin(Stdio::piped());
                let rm_out = run_child_captured(
                    rm_cmd,
                    "移除已删除检查点索引项",
                    DEFAULT_MAX_OUTPUT,
                    LOCAL_WRITE_TIMEOUT,
                    cancel,
                    Some(&to_remove),
                )?;
                if !rm_out.status.success() {
                    return Err(io::Error::other(format_git_failure(
                        "移除已删除检查点索引项",
                        rm_out.status,
                        &rm_out.stderr,
                        &rm_out.stdout,
                    )));
                }
            }
        } else {
            // 影子索引损坏时移除重建（不影响业务仓与已有提交对象）。
            let _ = fs::remove_file(shadow_index);
        }
    }

    if approved.is_empty() {
        let mut empty_cmd =
            shadow_command(Some(work_tree), shadow_git_dir, &["read-tree", "--empty"]);
        empty_cmd.env("GIT_INDEX_FILE", shadow_index);
        let out = run_child_captured(
            empty_cmd,
            "初始化空检查点树",
            4096,
            LOCAL_WRITE_TIMEOUT,
            cancel,
            None,
        )?;
        if !out.status.success() {
            return Err(io::Error::other(format_git_failure(
                "初始化空检查点树",
                out.status,
                &out.stderr,
                &out.stdout,
            )));
        }
    } else {
        for chunk in approved.chunks(ADD_CHUNK_SIZE) {
            let mut add_cmd = shadow_command(Some(work_tree), shadow_git_dir, &["add", "-f", "--"]);
            add_cmd.env("GIT_INDEX_FILE", shadow_index);
            for path in chunk {
                add_cmd.arg(path);
            }
            let out = run_child_captured(
                add_cmd,
                "写入检查点文件快照",
                DEFAULT_MAX_OUTPUT,
                LOCAL_WRITE_TIMEOUT,
                cancel,
                None,
            )?;
            if !out.status.success() {
                return Err(io::Error::other(format_git_failure(
                    "写入检查点文件快照",
                    out.status,
                    &out.stderr,
                    &out.stdout,
                )));
            }
        }
    }

    let mut wt_cmd = shadow_command(Some(work_tree), shadow_git_dir, &["write-tree"]);
    wt_cmd.env("GIT_INDEX_FILE", shadow_index);
    let wt_out = run_child_captured(
        wt_cmd,
        "生成检查点树对象",
        4096,
        LOCAL_WRITE_TIMEOUT,
        cancel,
        None,
    )?;
    if !wt_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "生成检查点树对象",
            wt_out.status,
            &wt_out.stderr,
            &wt_out.stdout,
        )));
    }
    let tree_str = String::from_utf8_lossy(&wt_out.stdout);
    let tree_oid =
        Oid::parse(tree_str.trim()).ok_or_else(|| io::Error::other("检查点 tree OID 输出无效"))?;

    if let (Some(prev_tree), Some(parent)) = (prev_tree_oid, parent_commit)
        && prev_tree == &tree_oid
    {
        return Ok(CapturedSnapshot {
            commit_oid: parent.clone(),
            tree_oid,
            reused_tree: true,
            excluded_paths,
        });
    }

    let mut args = vec!["commit-tree", tree_oid.as_str()];
    if let Some(parent) = parent_commit {
        args.push("-p");
        args.push(parent.as_str());
    }
    let mut ct_cmd = shadow_command(None, shadow_git_dir, &args);
    ct_cmd
        .env("GIT_AUTHOR_NAME", "GitSpace Checkpoint")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@gitspace.local")
        .env("GIT_COMMITTER_NAME", "GitSpace Checkpoint")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@gitspace.local")
        .env("GIT_AUTHOR_DATE", timestamp_rfc3339)
        .env("GIT_COMMITTER_DATE", timestamp_rfc3339)
        .stdin(Stdio::piped());
    let ct_out = run_child_captured(
        ct_cmd,
        "生成检查点提交对象",
        4096,
        LOCAL_WRITE_TIMEOUT,
        cancel,
        Some(message.as_bytes()),
    )?;
    if !ct_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "生成检查点提交对象",
            ct_out.status,
            &ct_out.stderr,
            &ct_out.stdout,
        )));
    }
    let commit_str = String::from_utf8_lossy(&ct_out.stdout);
    let commit_oid = Oid::parse(commit_str.trim())
        .ok_or_else(|| io::Error::other("检查点 commit OID 输出无效"))?;

    // 在影子裸库内建立 GC 锚点引用，绝不触碰业务仓库引用。
    let ref_cmd = shadow_command(
        None,
        shadow_git_dir,
        &["update-ref", worktree_ref_name, commit_oid.as_str()],
    );
    let ref_out = run_child_captured(
        ref_cmd,
        "更新检查点引用锚点",
        4096,
        LOCAL_WRITE_TIMEOUT,
        cancel,
        None,
    )?;
    if !ref_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "更新检查点引用锚点",
            ref_out.status,
            &ref_out.stderr,
            &ref_out.stdout,
        )));
    }

    Ok(CapturedSnapshot {
        commit_oid,
        tree_oid,
        reused_tree: false,
        excluded_paths,
    })
}

/// 解析 `git diff --name-status -z --find-renames` 的 NUL 分隔记录。
fn parse_name_status_z(bytes: &[u8], make_side: impl Fn() -> Side) -> io::Result<Vec<Change>> {
    let mut out = Vec::new();
    let mut fields = bytes.split(|b| *b == 0).filter(|s| !s.is_empty());
    while let Some(status_raw) = fields.next() {
        let status = std::str::from_utf8(status_raw)
            .map_err(|_| io::Error::other("检查点差异状态不是合法 UTF-8"))?;
        let code = status.chars().next().unwrap_or('M');
        if matches!(code, 'R' | 'C') {
            let old_raw = fields
                .next()
                .ok_or_else(|| io::Error::other("检查点重命名差异缺少原路径"))?;
            let new_raw = fields
                .next()
                .ok_or_else(|| io::Error::other("检查点重命名差异缺少新路径"))?;
            out.push(Change {
                side: make_side(),
                code,
                path: decode_path(new_raw)?,
                previous: Some(decode_path(old_raw)?),
            });
        } else {
            let path_raw = fields
                .next()
                .ok_or_else(|| io::Error::other("检查点差异缺少路径"))?;
            out.push(Change {
                side: make_side(),
                code,
                path: decode_path(path_raw)?,
                previous: None,
            });
        }
    }
    Ok(out)
}

/// 比较影子裸库内两个检查点提交（`left` 为 `None` 时与空树比较）。
pub fn diff_checkpoint_commits(
    shadow_git_dir: &Path,
    left: Option<&Oid>,
    right: &Oid,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<Change>> {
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
    if let Some(l) = left {
        args.push(l.as_str());
    }
    args.push(right.as_str());
    args.push("--");
    let cmd = shadow_command(None, shadow_git_dir, &args);
    let out = run_child_captured(
        cmd,
        "比较检查点提交差异",
        DEFAULT_MAX_OUTPUT,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "比较检查点提交差异",
            out.status,
            &out.stderr,
            &out.stdout,
        )));
    }
    let parent = left.cloned();
    let oid = right.clone();
    parse_name_status_z(&out.stdout, || Side::Commit {
        parent: parent.clone(),
        oid: oid.clone(),
    })
}

/// 简易隔离临时目录守卫（零额外依赖，`Drop` 时尽最大努力清理）。
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> io::Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pid = std::process::id();
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("{prefix}-{pid}-{ts}-{n}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 比较影子裸库内指定检查点与当前真实工作树（严格只读，零影子库写入）。
pub fn diff_checkpoint_to_worktree(
    work_tree: &Path,
    shadow_git_dir: &Path,
    base_cp: &Oid,
    max_file_bytes: u64,
    cancel: Option<&CancelToken>,
) -> io::Result<Vec<Change>> {
    let tmp = TempDirGuard::new("gitspace-cp-cmp")?;
    let tmp_idx = tmp.path().join("cmp.index");
    let mut rt_cmd = shadow_command(
        Some(work_tree),
        shadow_git_dir,
        &["read-tree", base_cp.as_str()],
    );
    rt_cmd.env("GIT_INDEX_FILE", &tmp_idx);
    let rt_out = run_child_captured(
        rt_cmd,
        "载入检查点基线索引",
        4096,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if !rt_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "载入检查点基线索引",
            rt_out.status,
            &rt_out.stderr,
            &rt_out.stdout,
        )));
    }
    let mut diff_cmd = shadow_command(
        Some(work_tree),
        shadow_git_dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-status",
            "-z",
            "--find-renames",
        ],
    );
    diff_cmd.env("GIT_INDEX_FILE", &tmp_idx);
    let diff_out = run_child_captured(
        diff_cmd,
        "比较检查点与工作树",
        DEFAULT_MAX_OUTPUT,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if !diff_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "比较检查点与工作树",
            diff_out.status,
            &diff_out.stderr,
            &diff_out.stdout,
        )));
    }
    let mut changes = parse_name_status_z(&diff_out.stdout, || Side::TreeToWorking {
        base: base_cp.clone(),
    })?;

    // 补充相对检查点新增的工作树文件（排除敏感与忽略文件）。
    let ls_cmd = shadow_command(
        None,
        shadow_git_dir,
        &["ls-tree", "-r", "--name-only", "-z", base_cp.as_str()],
    );
    let ls_out = run_child_captured(
        ls_cmd,
        "读取检查点文件清单",
        DEFAULT_MAX_OUTPUT,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    let mut in_base = BTreeSet::new();
    if !ls_out.status.success() {
        return Err(io::Error::other(format_git_failure(
            "读取检查点文件清单",
            ls_out.status,
            &ls_out.stderr,
            &ls_out.stdout,
        )));
    }
    for raw in ls_out.stdout.split(|b| *b == 0) {
        if !raw.is_empty() {
            in_base.insert(decode_path(raw)?);
        }
    }
    let already_reported: BTreeSet<PathBuf> = changes.iter().map(|c| c.path.clone()).collect();
    let (approved, _) = collect_approved_paths(work_tree, max_file_bytes, cancel)?;
    for rel in approved {
        if !in_base.contains(&rel) && !already_reported.contains(&rel) {
            changes.push(Change {
                side: Side::TreeToWorking {
                    base: base_cp.clone(),
                },
                code: 'A',
                path: rel,
                previous: None,
            });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(changes)
}

/// 从影子裸库读取指定提交中的单个普通文件内容（区分缺失与超出 `max_blob_bytes`）。
fn read_shadow_blob(
    shadow_git_dir: &Path,
    commit: &Oid,
    path: &Path,
    max_blob_bytes: u64,
    cancel: Option<&CancelToken>,
) -> io::Result<BlobRead> {
    let mut ls_cmd = shadow_command(
        None,
        shadow_git_dir,
        &["ls-tree", "-z", commit.as_str(), "--"],
    );
    ls_cmd.arg(path);
    let ls_out = run_child_captured(
        ls_cmd,
        "定位检查点文件对象",
        DEFAULT_MAX_OUTPUT,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if !ls_out.status.success() || ls_out.stdout.is_empty() {
        return Ok(BlobRead::Missing);
    }
    let Some(record) = ls_out.stdout.strip_suffix(&[0]) else {
        return Ok(BlobRead::Missing);
    };
    let mut parts = record.splitn(2, |b| *b == b'\t');
    let meta = std::str::from_utf8(parts.next().unwrap_or_default()).unwrap_or_default();
    let mut cols = meta.split(' ');
    let _mode = cols.next();
    let kind = cols.next();
    let Some(oid_str) = cols.next() else {
        return Ok(BlobRead::Missing);
    };
    if kind != Some("blob") {
        return Ok(BlobRead::Missing);
    }
    let Some(oid) = Oid::parse(oid_str) else {
        return Ok(BlobRead::Missing);
    };
    let sz_cmd = shadow_command(None, shadow_git_dir, &["cat-file", "-s", oid.as_str()]);
    let sz_out = run_child_captured(
        sz_cmd,
        "读取检查点对象大小",
        1024,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if sz_out.status.success()
        && let Ok(sz) = String::from_utf8_lossy(&sz_out.stdout)
            .trim()
            .parse::<u64>()
        && sz > max_blob_bytes
    {
        return Ok(BlobRead::Oversize);
    }
    let blob_cmd = shadow_command(None, shadow_git_dir, &["cat-file", "blob", oid.as_str()]);
    let blob_out = run_child_captured(
        blob_cmd,
        "读取检查点文件内容",
        max_blob_bytes,
        READ_TIMEOUT,
        cancel,
        None,
    )?;
    if !blob_out.status.success() {
        return Ok(BlobRead::Missing);
    }
    Ok(BlobRead::Bytes(blob_out.stdout))
}

/// 读取检查点差异单文件的左右两侧原始字节。
pub fn read_checkpoint_sides(
    work_tree: &Path,
    shadow_git_dir: &Path,
    change: &Change,
    max_blob_bytes: u64,
    cancel: Option<&CancelToken>,
) -> io::Result<CheckpointSides> {
    let old_path = change.previous.as_deref().unwrap_or(&change.path);
    let (left_read, right_read) = match &change.side {
        Side::Commit { parent, oid } => {
            let l = match parent {
                Some(p) => read_shadow_blob(shadow_git_dir, p, old_path, max_blob_bytes, cancel)?,
                None => BlobRead::Missing,
            };
            let r = read_shadow_blob(shadow_git_dir, oid, &change.path, max_blob_bytes, cancel)?;
            (l, r)
        }
        Side::TreeToWorking { base } => {
            let l = read_shadow_blob(shadow_git_dir, base, old_path, max_blob_bytes, cancel)?;
            let r = read_worktree_regular(work_tree, &change.path, max_blob_bytes)?;
            (l, r)
        }
        _ => {
            return Err(io::Error::other("不支持的检查点差异端点类型"));
        }
    };
    let mut oversize = false;
    let mut unpack = |r: BlobRead| -> Vec<u8> {
        match r {
            BlobRead::Bytes(b) => b,
            BlobRead::Oversize => {
                oversize = true;
                Vec::new()
            }
            BlobRead::Missing => Vec::new(),
        }
    };
    let left = unpack(left_read);
    let right = unpack(right_read);
    let fallback = if oversize {
        "文件超过对比体积上限（2 MiB），已跳过逐行差异".to_owned()
    } else if left.contains(&0) || right.contains(&0) {
        format!("二进制或含空字节 · {} → {} 字节", left.len(), right.len())
    } else {
        format!("文本长度 {} → {} 字节", left.len(), right.len())
    };
    Ok(CheckpointSides {
        left,
        right,
        oversize,
        fallback,
    })
}

/// 安全读取工作树内单个普通文件（拒绝越界、软链，区分超限与缺失）。
fn read_worktree_regular(work_tree: &Path, rel: &Path, max_bytes: u64) -> io::Result<BlobRead> {
    if !work_path(rel) {
        return Err(io::Error::other("工作树文件路径越界"));
    }
    let full = work_tree.join(rel);
    let Ok(meta) = fs::symlink_metadata(&full) else {
        return Ok(BlobRead::Missing);
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Ok(BlobRead::Missing);
    }
    if meta.len() > max_bytes {
        return Ok(BlobRead::Oversize);
    }
    let mut file = fs::File::open(&full)?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.by_ref().take(max_bytes).read_to_end(&mut buf)?;
    Ok(BlobRead::Bytes(buf))
}

/// 生成单文件统一补丁（UTF-8 文本，超过上限时安全截断）。
pub fn diff_checkpoint_unified_patch(
    work_tree: &Path,
    shadow_git_dir: &Path,
    change: &Change,
    max_blob_bytes: u64,
    max_patch_bytes: usize,
    cancel: Option<&CancelToken>,
) -> io::Result<(String, bool)> {
    let sides = read_checkpoint_sides(work_tree, shadow_git_dir, change, max_blob_bytes, cancel)?;
    if sides.oversize || sides.left.contains(&0) || sides.right.contains(&0) {
        return Ok((sides.fallback, sides.oversize));
    }
    let left_text = String::from_utf8_lossy(&sides.left);
    let right_text = String::from_utf8_lossy(&sides.right);
    let path_disp = change.path.display().to_string();
    let old_disp = change
        .previous
        .as_ref()
        .map_or_else(|| path_disp.clone(), |p| p.display().to_string());
    let (text, trunc) = gitspace_domain::checkpoints::unified_text_diff(
        &format!("a/{old_disp}"),
        &format!("b/{path_disp}"),
        &left_text,
        &right_text,
        max_patch_bytes,
    );
    Ok((text, trunc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .args(args)
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
            Ok(o) => panic!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(e) => panic!("git spawn failed: {e}"),
        }
    }

    /// 完整验证 REQ-20261224-006：新增后删除仍可逐轮查看，且业务仓 HEAD/暂存/历史零污染，敏感文件被排除而含 password 源码被保留。
    #[test]
    fn round_checkpoints_preserve_intermediate_edits_without_polluting_repo()
    -> Result<(), Box<dyn std::error::Error>> {
        let repo = TempDirGuard::new("gitspace-cp-repo")?;
        let store = TempDirGuard::new("gitspace-cp-store")?;
        let shadow_git = store.path().join("shadow.git");
        let shadow_idx = store.path().join("shadow.idx");

        git_ok(repo.path(), &["init", "-b", "main"]);
        fs::write(repo.path().join(".gitignore"), "ignored.log\n")?;
        fs::write(repo.path().join("auth.rs"), "pub fn check_password() {}\n")?;
        fs::write(repo.path().join("中文笔记.txt"), "初始\n")?;
        git_ok(
            repo.path(),
            &["add", ".gitignore", "auth.rs", "中文笔记.txt"],
        );
        git_ok(repo.path(), &["commit", "-m", "init"]);

        // 在业务仓制造已暂存与未跟踪敏感/忽略文件，断言检查点不改变任何一项。
        fs::write(repo.path().join("staged.txt"), "kept staged\n")?;
        git_ok(repo.path(), &["add", "staged.txt"]);
        fs::write(repo.path().join("ignored.log"), "noise\n")?;
        fs::write(repo.path().join(".env"), "API_KEY=should_skip\n")?;
        let head_before = git_ok(repo.path(), &["rev-parse", "HEAD"]);
        let refs_before = git_ok(repo.path(), &["for-each-ref"]);
        let status_before = git_ok(repo.path(), &["status", "--porcelain"]);

        let cp0 = capture_worktree_snapshot(
            repo.path(),
            &shadow_git,
            &shadow_idx,
            "refs/checkpoints/wt/latest",
            None,
            None,
            "initial",
            "2026-12-25T09:00:00+08:00",
            10 * 1024 * 1024,
            None,
        )?;
        assert!(!cp0.reused_tree);
        assert!(cp0.excluded_paths.iter().any(|p| p == ".env"));

        // 第一轮新增一行。
        fs::write(
            repo.path().join("auth.rs"),
            "pub fn check_password() {}\n// round 1 line\n",
        )?;
        fs::write(repo.path().join("untracked_new.txt"), "round 1 new\n")?;
        let cp1 = capture_worktree_snapshot(
            repo.path(),
            &shadow_git,
            &shadow_idx,
            "refs/checkpoints/wt/latest",
            Some(&cp0.commit_oid),
            Some(&cp0.tree_oid),
            "round 1",
            "2026-12-25T09:05:00+08:00",
            10 * 1024 * 1024,
            None,
        )?;
        assert!(!cp1.reused_tree);

        // 第二轮删除第一轮新增行，回到与初始基线一致。
        fs::write(repo.path().join("auth.rs"), "pub fn check_password() {}\n")?;
        fs::remove_file(repo.path().join("untracked_new.txt"))?;
        let cp2 = capture_worktree_snapshot(
            repo.path(),
            &shadow_git,
            &shadow_idx,
            "refs/checkpoints/wt/latest",
            Some(&cp1.commit_oid),
            Some(&cp1.tree_oid),
            "round 2",
            "2026-12-25T09:10:00+08:00",
            10 * 1024 * 1024,
            None,
        )?;

        // 验证业务仓零污染。
        assert_eq!(git_ok(repo.path(), &["rev-parse", "HEAD"]), head_before);
        assert_eq!(git_ok(repo.path(), &["for-each-ref"]), refs_before);
        assert_eq!(
            git_ok(repo.path(), &["status", "--porcelain"]),
            status_before
        );

        // 验证 cp0 -> cp1 新增，cp1 -> cp2 删除，cp0 -> cp2 空。
        let d01 =
            diff_checkpoint_commits(&shadow_git, Some(&cp0.commit_oid), &cp1.commit_oid, None)?;
        assert!(
            d01.iter()
                .any(|c| c.path == Path::new("auth.rs") && c.code == 'M')
        );
        assert!(
            d01.iter()
                .any(|c| c.path == Path::new("untracked_new.txt") && c.code == 'A')
        );
        let d12 =
            diff_checkpoint_commits(&shadow_git, Some(&cp1.commit_oid), &cp2.commit_oid, None)?;
        assert!(
            d12.iter()
                .any(|c| c.path == Path::new("auth.rs") && c.code == 'M')
        );
        assert!(
            d12.iter()
                .any(|c| c.path == Path::new("untracked_new.txt") && c.code == 'D')
        );
        let d02 =
            diff_checkpoint_commits(&shadow_git, Some(&cp0.commit_oid), &cp2.commit_oid, None)?;
        assert!(d02.is_empty());

        // 验证 TreeToWorking 对比（修改工作树后与 cp2 对比，不写影子库）。
        fs::write(repo.path().join("中文笔记.txt"), "初始\n实时变更\n")?;
        let d_wt = diff_checkpoint_to_worktree(
            repo.path(),
            &shadow_git,
            &cp2.commit_oid,
            10 * 1024 * 1024,
            None,
        )?;
        assert!(
            d_wt.iter()
                .any(|c| c.path == Path::new("中文笔记.txt") && c.code == 'M')
        );

        // 验证重复拍摄无变化树时复用。
        let cp2_dup = capture_worktree_snapshot(
            repo.path(),
            &shadow_git,
            &shadow_idx,
            "refs/checkpoints/wt/latest",
            Some(&cp2.commit_oid),
            Some(&cp2.tree_oid),
            "dup",
            "2026-12-25T09:11:00+08:00",
            10 * 1024 * 1024,
            None,
        )?;
        assert!(!cp2_dup.reused_tree); // 工作树有新变更
        let cp3_dup = capture_worktree_snapshot(
            repo.path(),
            &shadow_git,
            &shadow_idx,
            "refs/checkpoints/wt/latest",
            Some(&cp2_dup.commit_oid),
            Some(&cp2_dup.tree_oid),
            "dup2",
            "2026-12-25T09:12:00+08:00",
            10 * 1024 * 1024,
            None,
        )?;
        assert!(cp3_dup.reused_tree);
        Ok(())
    }

    #[test]
    fn ensure_shadow_store_is_idempotent_and_rejects_regular_file() -> io::Result<()> {
        let tmp = TempDirGuard::new("gitspace-cp-idemp")?;
        let shadow = tmp.path().join("shadow.git");
        ensure_shadow_store(&shadow)?;
        assert!(shadow.join("HEAD").is_file());
        // 二次调用必须幂等。
        ensure_shadow_store(&shadow)?;

        let bad_file = tmp.path().join("not-a-dir");
        fs::write(&bad_file, "x")?;
        assert!(ensure_shadow_store(&bad_file).is_err());
        Ok(())
    }

    #[test]
    fn diff_checkpoint_commits_rejects_missing_shadow_dir() -> io::Result<()> {
        let tmp = TempDirGuard::new("gitspace-cp-missing")?;
        let missing = tmp.path().join("missing.git");
        let oid =
            Oid::parse(&"a".repeat(40)).ok_or_else(|| io::Error::other("invalid synthetic oid"))?;
        assert!(diff_checkpoint_commits(&missing, None, &oid, None).is_err());
        Ok(())
    }
}
