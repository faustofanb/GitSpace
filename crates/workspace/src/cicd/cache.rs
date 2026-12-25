//! 纯 Rust 本地构建制品内容指纹缓存。
//! 指纹涵盖已跟踪/未忽略文件、本地 `.env*`/`.npmrc`/`.browserslistrc`、关键构建环境变量与构建命令。
//! 构建前尝试命中恢复；构建后再次核算指纹一致才原子写入并保留最近 5 份。

use super::archive::file_sha256;
use gitspace_application::Sha256Hasher;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_CACHE_ENTRIES: usize = 5;
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".turbo",
    ".cache",
    ".temp",
    "node_modules",
    "dist",
    "dist-ssr",
    ".output",
    ".nitro",
    "coverage",
    "output",
    "logs",
    "target",
];

fn feed(hasher: &mut Sha256Hasher, key: &str, value: &[u8]) {
    hasher.update(key.as_bytes());
    hasher.update(&[0]);
    hasher.update(value.len().to_string().as_bytes());
    hasher.update(&[0]);
    hasher.update(value);
    hasher.update(&[0]);
}

/// 判断文件名是否为需纳入缓存指纹的本地环境配置。
fn is_local_config_name(name: &str) -> bool {
    name == ".npmrc" || name == ".browserslistrc" || name == ".env" || name.starts_with(".env.")
}

/// 递归收集未在忽略清单中的本地配置文件路径。
fn collect_local_configs(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_str()) {
                collect_local_configs(root, &path, out);
            }
        } else if ft.is_file()
            && is_local_config_name(&name)
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.insert(rel.to_string_lossy().into_owned());
        }
    }
}

/// 采集 `HEAD^{tree}` OID 与脏/未跟踪文件列表（非 Git 仓或无 `HEAD` 时返回 `None`）。
fn git_tree_and_dirty_files(work_dir: &Path) -> Option<(String, BTreeSet<String>)> {
    let tree_out = std::process::Command::new("git")
        .current_dir(work_dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{tree}"])
        .output()
        .ok()?;
    if !tree_out.status.success() {
        return None;
    }
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_owned();
    if tree_oid.is_empty() {
        return None;
    }
    let st_out = std::process::Command::new("git")
        .current_dir(work_dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain=v1", "-z", "-uall"])
        .output()
        .ok()?;
    if !st_out.status.success() {
        return None;
    }
    let mut dirty = BTreeSet::new();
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
            && !orig.is_empty()
        {
            dirty.insert(String::from_utf8_lossy(orig).into_owned());
        }
    }
    Some((tree_oid, dirty))
}

/// 超过 16 MiB 的脏/未跟踪文件按 `(size, mtime_ns)` 生成元数据指纹，避免整文件哈希拖慢构建。
const LARGE_FILE_META_THRESHOLD: u64 = 16 * 1024 * 1024;

/// 计算指定工作目录与构建命令的内容指纹（64 位小写十六进制）。
/// 优先使用 `HEAD^{tree}` OID + 脏/未跟踪文件与本地配置增量指纹；非 Git 仓时回退全量文件遍历。
pub(super) fn compute_build_cache_key(
    work_dir: &Path,
    target_id: &str,
    pre_build_cmd: &[String],
    build_cmd: &[String],
    artifact_path: &str,
) -> io::Result<String> {
    let mut hasher = Sha256Hasher::new();
    feed(&mut hasher, "target", target_id.as_bytes());
    feed(&mut hasher, "pre_cmd", pre_build_cmd.join("\0").as_bytes());
    feed(&mut hasher, "cmd", build_cmd.join("\0").as_bytes());
    feed(&mut hasher, "artifact", artifact_path.as_bytes());

    let mut files: BTreeSet<String> =
        if let Some((tree_oid, dirty)) = git_tree_and_dirty_files(work_dir) {
            feed(&mut hasher, "head_tree", tree_oid.as_bytes());
            dirty
        } else {
            gitspace_git::cicd::list_tracked_and_untracked_files(work_dir)?
                .into_iter()
                .collect()
        };
    collect_local_configs(work_dir, work_dir, &mut files);

    for rel in &files {
        let abs = work_dir.join(rel);
        match fs::symlink_metadata(&abs) {
            Err(_) => feed(&mut hasher, rel, b"<missing>"),
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::read_link(&abs)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                feed(&mut hasher, &format!("{rel}:symlink"), target.as_bytes());
            }
            Ok(meta) if meta.is_file() => {
                if meta.len() > LARGE_FILE_META_THRESHOLD {
                    let mtime_ns = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos());
                    let fp = format!("meta:{}:{mtime_ns}", meta.len());
                    feed(&mut hasher, rel, fp.as_bytes());
                } else {
                    let digest = file_sha256(&abs)?;
                    feed(&mut hasher, rel, digest.as_bytes());
                }
            }
            Ok(_) => {}
        }
    }

    // 纳入关键前端/构建环境变量。
    let mut env_keys = BTreeSet::new();
    for (k, _) in std::env::vars() {
        if k.starts_with("VITE_")
            || k.starts_with("BROWSERSLIST")
            || k.starts_with("npm_config_")
            || matches!(
                k.as_str(),
                "NODE_ENV" | "CI" | "TZ" | "LANG" | "LC_ALL" | "SOURCE_DATE_EPOCH"
            )
        {
            env_keys.insert(k);
        }
    }
    for k in env_keys {
        let v = std::env::var(&k).unwrap_or_default();
        feed(&mut hasher, &format!("env:{k}"), v.as_bytes());
    }

    Ok(hasher.finalize_hex())
}

fn cache_entry_paths(cache_dir: &Path, key: &str) -> (PathBuf, PathBuf) {
    let safe_key: String = key.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let bin = cache_dir.join(format!("{safe_key}.artifact"));
    let sha = cache_dir.join(format!("{safe_key}.sha256"));
    (bin, sha)
}

/// 尝试从缓存恢复构建产物到目标路径；损坏、缺失或校验不符一律返回 `false` 并退回真实构建。
pub(super) fn restore_cached_artifact(cache_dir: &Path, key: &str, destination: &Path) -> bool {
    let (artifact, sha_path) = cache_entry_paths(cache_dir, key);
    if !artifact.is_file() || !sha_path.is_file() {
        return false;
    }
    let Ok(expected) = fs::read_to_string(&sha_path) else {
        return false;
    };
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    let Ok(actual) = file_sha256(&artifact) else {
        return false;
    };
    if actual != expected {
        return false;
    }
    if let Some(parent) = destination.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    fs::copy(&artifact, destination).is_ok()
}

/// 将单文件构建产物原子写入缓存并保留最近 5 份。
pub(super) fn store_cached_artifact(cache_dir: &Path, key: &str, source: &Path) -> io::Result<()> {
    if !source.is_file() {
        return Ok(());
    }
    fs::create_dir_all(cache_dir)?;
    let (artifact, sha_path) = cache_entry_paths(cache_dir, key);
    let tmp = artifact.with_extension(format!("artifact.{}.tmp", std::process::id()));
    fs::copy(source, &tmp)?;
    let checksum = file_sha256(&tmp)?;
    fs::rename(&tmp, &artifact)?;
    let sha_tmp = sha_path.with_extension(format!("sha256.{}.tmp", std::process::id()));
    fs::write(&sha_tmp, format!("{checksum}\n"))?;
    fs::rename(&sha_tmp, &sha_path)?;

    // 保留最近 5 份缓存，避免长期发版占满磁盘。
    let mut entries = Vec::new();
    for entry in fs::read_dir(cache_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".artifact") {
            continue;
        }
        let stem = name.trim_end_matches(".artifact").to_owned();
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        entries.push((modified, stem));
    }
    entries.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, stem) in entries.into_iter().skip(MAX_CACHE_ENTRIES) {
        let _ = fs::remove_file(cache_dir.join(format!("{stem}.artifact")));
        let _ = fs::remove_file(cache_dir.join(format!("{stem}.sha256")));
    }
    Ok(())
}
