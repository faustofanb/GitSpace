//! 本地 CI 构建产物解析、符号链接拦截、Unix 权限修复、目录 ZIP 打包、完整性与入口校验。

use gitspace_application::Sha256Hasher;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    time::UNIX_EPOCH,
};

/// 单个构建产物经校验后的元信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VerifiedArtifact {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: Option<String>,
}

/// 在工作目录下解析相对产物路径（支持末段包含单个 `*` 通配，优先取最新修改项）。
pub(super) fn resolve_artifact(base: &Path, pattern: &str) -> io::Result<PathBuf> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "未配置产物路径",
        ));
    }
    if !pat.contains('*') {
        let p = if Path::new(pat).is_absolute() {
            PathBuf::from(pat)
        } else {
            base.join(pat)
        };
        if p.exists() {
            return Ok(p);
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("未找到产物 · {pat}"),
        ));
    }
    let rel = Path::new(pat);
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let file_pat = rel
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "无效的产物通配模式"))?;
    let (prefix, suffix) = file_pat
        .split_once('*')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "仅支持末段单个 * 通配"))?;
    let dir = if parent.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(parent)
    };
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(prefix)
            && name.ends_with(suffix)
            && name.len() >= prefix.len() + suffix.len()
        {
            let path = entry.path();
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| modified > *t) {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, p)| p)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("未匹配到产物 · {pat}")))
}

/// 递归检测目录下是否包含符号链接。
pub(super) fn check_no_symlinks(root: &Path) -> io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(io::Error::other(format!(
                    "产物包含符号链接，拒绝打包发布 · {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

/// 在 Unix 上为目录及其内容补充通用可读/遍历权限（`a+rX`），避免 `umask 077` 导致静态服务 403。
pub(super) fn normalize_unix_permissions(root: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut stack = vec![root.to_path_buf()];
        while let Some(path) = stack.pop() {
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            let cur = meta.permissions().mode();
            let target = if meta.is_dir() || cur & 0o111 != 0 {
                cur | 0o555
            } else {
                cur | 0o444
            };
            if target != cur {
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(target));
            }
            if meta.is_dir()
                && let Ok(entries) = fs::read_dir(&path)
            {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = root;
    }
    Ok(())
}

/// 清洗归档工具的 `stderr`/`stdout` 字节输出并合并为完整多行诊断文本。
fn format_archive_output(stderr: &[u8], stdout: &[u8]) -> String {
    let clean = |bytes: &[u8]| -> String {
        gitspace_domain::strip_ansi_and_control(&String::from_utf8_lossy(bytes))
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    };
    let err = clean(stderr);
    let out = clean(stdout);
    match (err.is_empty(), out.is_empty()) {
        (true, true) => String::new(),
        (false, true) => err,
        (true, false) => out,
        (false, false) => {
            if err.contains(&out) {
                err
            } else {
                format!("{err}\n{out}")
            }
        }
    }
}

/// 将指定目录打包为 ZIP 归档（打包前自动规范权限）。
pub(super) fn package_dir_as_zip(source_dir: &Path, dest_zip: &Path) -> io::Result<()> {
    if let Some(parent) = dest_zip.parent() {
        fs::create_dir_all(parent)?;
    }
    if dest_zip.exists() {
        fs::remove_file(dest_zip)?;
    }
    normalize_unix_permissions(source_dir)?;
    let output = Command::new("zip")
        .current_dir(source_dir)
        .args(["-qry"])
        .arg(dest_zip)
        .arg(".")
        .output()
        .map_err(|e| io::Error::other(format!("无法调用 zip 打包目录 · {e}")))?;
    if !output.status.success() {
        let detail = format_archive_output(&output.stderr, &output.stdout);
        let code = output.status.code().unwrap_or(-1);
        return Err(io::Error::other(if detail.is_empty() {
            format!("zip 打包失败（退出码 {code}）· {}", source_dir.display())
        } else if detail.contains('\n') {
            format!(
                "zip 打包失败（退出码 {code}）· {}\n{detail}",
                source_dir.display()
            )
        } else {
            format!(
                "zip 打包失败（退出码 {code}）· {}：{detail}",
                source_dir.display()
            )
        }));
    }
    Ok(())
}

/// 使用系统 `unzip -tq` 校验 ZIP/JAR/WGT 归档完整性。
pub(super) fn verify_zip_integrity(path: &Path) -> io::Result<()> {
    let output = Command::new("unzip").args(["-tq"]).arg(path).output();
    match output {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let detail = format_archive_output(&out.stderr, &out.stdout);
            let code = out.status.code().unwrap_or(-1);
            Err(io::Error::other(if detail.is_empty() {
                format!(
                    "归档完整性校验失败（unzip 退出码 {code}）· {}",
                    path.display()
                )
            } else if detail.contains('\n') {
                format!(
                    "归档完整性校验失败（unzip 退出码 {code}）· {}\n{detail}",
                    path.display()
                )
            } else {
                format!(
                    "归档完整性校验失败（unzip 退出码 {code}）· {}：{detail}",
                    path.display()
                )
            }))
        }
        // 若本机未安装 unzip，回退至魔数校验已完成的结果。
        Err(_) => Ok(()),
    }
}

/// 校验归档内部或 JSON 清洗目标的相对路径（禁止空串、前导 `-`、控制符、绝对路径与 `..`）。
pub(super) fn validate_safe_archive_rel_path(raw: &str) -> io::Result<PathBuf> {
    let trimmed = raw.trim();
    let entry = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if entry.is_empty()
        || entry.starts_with('-')
        || entry.contains('\0')
        || entry.chars().any(char::is_control)
        || entry.contains('\\')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("归档相对路径非法或包含选项注入特征：{raw}"),
        ));
    }
    let rel = PathBuf::from(entry);
    if rel.is_absolute()
        || rel.components().any(|c| {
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
            format!("归档相对路径禁止绝对路径或父目录穿越：{raw}"),
        ));
    }
    Ok(rel)
}

/// 读取归档或目录中的必需入口文件内容（上限 2 MiB）。
fn read_entry_content(path: &Path, entry_name: &str) -> io::Result<String> {
    let rel = validate_safe_archive_rel_path(entry_name)?;
    let entry = rel.to_string_lossy().into_owned();
    if path.is_dir() {
        let root_canon = path.canonicalize()?;
        let target = root_canon.join(&rel);
        let meta = target.symlink_metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other(format!(
                "产物目录缺少必需常规文件入口（禁止符号链接）· {entry}"
            )));
        }
        let target_canon = target.canonicalize()?;
        if !target_canon.starts_with(&root_canon) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("归档入口越出产物目录边界：{entry}"),
            ));
        }
        return fs::read_to_string(target_canon);
    }
    let out = Command::new("unzip")
        .args(["-p", "--"])
        .arg(path)
        .arg(&entry)
        .output()
        .map_err(|e| io::Error::other(format!("无法读取归档入口 {entry} · {e}")))?;
    if !out.status.success() {
        return Err(io::Error::other(format!("归档缺少必需入口 · {entry}")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 流式计算普通文件的 SHA256 摘要（小写十六进制）。
pub(super) fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// 计算文件或目录字节总大小，并按配置执行归档完整性、软链、必需入口与特征字符串校验。
pub(super) fn verify_and_prepare_artifact(
    source_path: &Path,
    package_zip_dest: Option<&Path>,
    check_archive: bool,
    forbid_symlinks: bool,
    required_entry: Option<&str>,
    entry_pattern: Option<&str>,
) -> io::Result<VerifiedArtifact> {
    if source_path.is_dir() && forbid_symlinks {
        check_no_symlinks(source_path)?;
    }

    let final_path = if source_path.is_dir()
        && let Some(dest) = package_zip_dest
    {
        if let Some(entry) = required_entry.map(str::trim).filter(|s| !s.is_empty()) {
            let content = read_entry_content(source_path, entry)?;
            if let Some(pat) = entry_pattern.map(str::trim).filter(|s| !s.is_empty())
                && !content.contains(pat)
            {
                return Err(io::Error::other(format!(
                    "产物入口 {entry} 未匹配预期标识 · {pat}"
                )));
            }
        }
        package_dir_as_zip(source_path, dest)?;
        dest.to_path_buf()
    } else {
        source_path.to_path_buf()
    };

    if final_path.is_file() {
        let len = fs::metadata(&final_path)?.len();
        if len == 0 {
            return Err(io::Error::other(format!(
                "产物文件为空 · {}",
                final_path.display()
            )));
        }
        if check_archive {
            let ext = final_path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "zip" | "jar" | "wgt") {
                let mut f = File::open(&final_path)?;
                let mut magic = [0u8; 4];
                let n = f.read(&mut magic)?;
                if n < 4 || magic[0] != b'P' || magic[1] != b'K' {
                    return Err(io::Error::other(format!(
                        "归档完整性校验失败（非有效 ZIP/JAR 头）· {}",
                        final_path.display()
                    )));
                }
                verify_zip_integrity(&final_path)?;
            }
        }
        if let Some(entry) = required_entry.map(str::trim).filter(|s| !s.is_empty()) {
            let content = read_entry_content(&final_path, entry)?;
            if let Some(pat) = entry_pattern.map(str::trim).filter(|s| !s.is_empty())
                && !content.contains(pat)
            {
                return Err(io::Error::other(format!(
                    "产物入口 {entry} 未匹配预期标识 · {pat}"
                )));
            }
        }
        let sha256 = file_sha256(&final_path).ok();
        return Ok(VerifiedArtifact {
            path: final_path,
            bytes: len,
            sha256,
        });
    }

    if final_path.is_dir() {
        if let Some(entry) = required_entry.map(str::trim).filter(|s| !s.is_empty()) {
            let content = read_entry_content(&final_path, entry)?;
            if let Some(pat) = entry_pattern.map(str::trim).filter(|s| !s.is_empty())
                && !content.contains(pat)
            {
                return Err(io::Error::other(format!(
                    "产物入口 {entry} 未匹配预期标识 · {pat}"
                )));
            }
        }
        let mut total = 0u64;
        let mut count = 0usize;
        let mut stack = vec![final_path.clone()];
        while let Some(dir) = stack.pop() {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    if let Ok(meta) = entry.metadata() {
                        if meta.is_file() {
                            total += meta.len();
                            count += 1;
                        } else if meta.is_dir() {
                            stack.push(entry.path());
                        }
                    }
                }
            }
        }
        if count == 0 {
            return Err(io::Error::other(format!(
                "产物目录为空 · {}",
                final_path.display()
            )));
        }
        return Ok(VerifiedArtifact {
            path: final_path,
            bytes: total,
            sha256: None,
        });
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("产物不可读 · {}", final_path.display()),
    ))
}
