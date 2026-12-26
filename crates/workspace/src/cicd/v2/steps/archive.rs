//! 归档打包与声明式 JSON 清洗步骤（支持 ZIP 与 WGT 热更新包）。
//! 在打包前按需剥离敏感/冗余 JSON 节点（如 `plus.distribute`）、校验必需字段，
//! 修复 Unix 权限 (`a+rX`)，计算 SHA-256 与 MD5 摘要。

use super::{StepExecCtx, StepOutcome, json_delete_path, json_get_path, json_value_to_string};
use crate::cicd::{
    CicdRunMode,
    archive::{check_no_symlinks, file_sha256, normalize_unix_permissions},
    is_aborted,
    v2::md5::file_md5_hex,
};
use gitspace_domain::cicd::{ArchivePackStep, ArtifactExprValue, ArtifactRecord};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

/// 定位 `zip` 可执行文件（优先使用 `.conf` 中配置的额外工具目录）。
fn resolve_zip_bin(extra_tool_bins: &[PathBuf]) -> PathBuf {
    for dir in extra_tool_bins {
        let cand = dir.join("zip");
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("zip")
}

/// 执行 `ArchivePack` 步骤。
pub(super) fn run_archive_pack(
    ctx: &mut StepExecCtx<'_>,
    spec: &ArchivePackStep,
) -> io::Result<StepOutcome> {
    let src_raw = ctx.eval_str(&spec.source_path)?;
    let out_raw = ctx.eval_str(&spec.output_path)?;
    let source_dir = if Path::new(&src_raw).is_absolute() {
        PathBuf::from(&src_raw)
    } else {
        ctx.work_dir.join(&src_raw)
    };
    let dest_archive = if Path::new(&out_raw).is_absolute() {
        PathBuf::from(&out_raw)
    } else {
        ctx.job_artifact_dir.join(&out_raw)
    };

    let art_name = if spec.artifact_name.trim().is_empty() {
        "package".to_owned()
    } else {
        spec.artifact_name.trim().to_owned()
    };
    if ctx.mode == CicdRunMode::DryRun {
        let path_str = dest_archive.display().to_string();
        ctx.expr_ctx.local_artifacts.insert(
            art_name.clone(),
            ArtifactExprValue {
                path: path_str.clone(),
                bytes: 0,
                size_kb: 0,
                sha256: Some("0".repeat(64)),
                md5: Some("0".repeat(32)),
            },
        );
        ctx.emit(format!(
            "预演打包：{} → {}（{} 条 JSON 清洗规则）",
            source_dir.display(),
            dest_archive.display(),
            spec.json_transforms.len()
        ));
        let mut outputs_public = BTreeMap::new();
        outputs_public.insert("artifact_path".into(), path_str);
        return Ok(StepOutcome {
            outputs_public,
            exit_code: Some(0),
            ..Default::default()
        });
    }

    if !source_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("待打包源目录不存在 · {}", source_dir.display()),
        ));
    }
    if spec.forbid_symlinks {
        check_no_symlinks(&source_dir)?;
    }
    if spec.normalize_permissions {
        normalize_unix_permissions(&source_dir)?;
    }

    // 执行声明式 JSON 清洗变换，产出写入 0700 临时目录等待二次注入归档。
    let staging = tempfile::tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700));
    }
    let source_canon = source_dir.canonicalize()?;
    let staging_canon = staging.path().canonicalize()?;
    let mut staged_files: Vec<(String, PathBuf)> = Vec::new();
    for tf in &spec.json_transforms {
        let trimmed = tf.relative_path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rel_buf = crate::cicd::archive::validate_safe_archive_rel_path(trimmed)?;
        let rel = rel_buf.to_string_lossy().into_owned();
        let orig_path = source_canon.join(&rel_buf);
        let orig_meta = orig_path.symlink_metadata().map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("归档 JSON 清洗目标文件不存在 · {}", orig_path.display()),
            )
        })?;
        if !orig_meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("归档 JSON 清洗目标必须是常规文件（禁止符号链接）· {rel}"),
            ));
        }
        let orig_canon = orig_path.canonicalize()?;
        if !orig_canon.starts_with(&source_canon) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("归档 JSON 清洗目标越出源目录边界 · {rel}"),
            ));
        }
        let raw_text = fs::read_to_string(&orig_canon)?;
        let mut json: Value = serde_json::from_str(&raw_text).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("JSON 清洗解析失败（{rel}）· {e}"),
            )
        })?;
        for req in &tf.required_paths {
            let val = json_get_path(&json, req)
                .map(json_value_to_string)
                .unwrap_or_default();
            if val.trim().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("JSON 清洗校验失败：{rel} 缺少必需字段 `{req}`"),
                ));
            }
        }
        for del in &tf.delete_paths {
            json_delete_path(&mut json, del);
            ctx.emit(format!("已清洗 {rel} 中的字段 `{del}`"));
        }
        let out_file = staging_canon.join(&rel_buf);
        if let Some(parent) = out_file.parent() {
            fs::create_dir_all(parent)?;
            let parent_canon = parent.canonicalize()?;
            if !parent_canon.starts_with(&staging_canon) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("归档暂存目录越界 · {rel}"),
                ));
            }
        }
        let encoded = serde_json::to_vec(&json)
            .map_err(|e| io::Error::other(format!("序列化清洗后 JSON 失败 · {e}")))?;
        fs::write(&out_file, encoded)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out_file, fs::Permissions::from_mode(0o644));
        }
        staged_files.push((rel, out_file));
    }

    if let Some(parent) = dest_archive.parent() {
        fs::create_dir_all(parent)?;
    }
    if dest_archive.exists() {
        fs::remove_file(&dest_archive)?;
    }

    if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "归档打包已中止"));
    }
    let zip_bin = resolve_zip_bin(ctx.extra_tool_bins);
    let mut zip_cmd = Command::new(&zip_bin);
    zip_cmd
        .current_dir(&source_dir)
        .args(["-qry"])
        .arg(&dest_archive)
        .arg(".");
    let mut excludes = spec.exclude_patterns.clone();
    // 确保被清洗替换的原文件不会被先塞进压缩包
    for (rel, _) in &staged_files {
        if !excludes.iter().any(|x| x == rel) {
            excludes.push(rel.clone());
        }
        let dotted = format!("./{rel}");
        if !excludes.iter().any(|x| x == &dotted) {
            excludes.push(dotted);
        }
    }
    if !excludes.is_empty() {
        zip_cmd.arg("-x");
        for pat in &excludes {
            zip_cmd.arg(pat);
        }
    }
    let st = zip_cmd
        .status()
        .map_err(|e| io::Error::other(format!("无法调用系统 zip 工具 · {e}")))?;
    // 若源目录仅包含被 json_transforms 排除的文件，zip 会返回退出码 12（nothing to do），
    // 此时放行并由后续 staged_files 步骤直接写入清洗后的文件创建归档。
    let zip_code = st.code().unwrap_or(-1);
    if !st.success() && !(zip_code == 12 && !staged_files.is_empty()) {
        return Err(io::Error::other(format!(
            "zip 打包失败（退出码 {zip_code}）· {}",
            source_dir.display()
        )));
    }

    // 追加清洗后的 JSON 文件进归档根目录对应相对路径
    for (rel, _) in &staged_files {
        if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "归档打包已中止"));
        }
        let add_st = Command::new(&zip_bin)
            .current_dir(&staging_canon)
            .args(["-q"])
            .arg(&dest_archive)
            .arg("--")
            .arg(rel)
            .status()
            .map_err(|e| io::Error::other(format!("无法将清洗后文件写入归档 · {e}")))?;
        if !add_st.success() {
            return Err(io::Error::other(format!(
                "向归档写入 {rel} 失败（退出码 {}）",
                add_st.code().unwrap_or(-1)
            )));
        }
    }

    let bytes = fs::metadata(&dest_archive)?.len();
    if bytes == 0 {
        return Err(io::Error::other(format!(
            "打包输出文件为空 · {}",
            dest_archive.display()
        )));
    }
    let sha256 = file_sha256(&dest_archive).ok();
    let md5 = file_md5_hex(&dest_archive).ok();
    let size_kb = bytes.div_ceil(1024);
    let art_name = if spec.artifact_name.trim().is_empty() {
        "package".to_owned()
    } else {
        spec.artifact_name.trim().to_owned()
    };
    let path_str = dest_archive.display().to_string();
    ctx.expr_ctx.local_artifacts.insert(
        art_name.clone(),
        ArtifactExprValue {
            path: path_str.clone(),
            bytes,
            size_kb,
            sha256: sha256.clone(),
            md5: md5.clone(),
        },
    );
    ctx.emit(format!(
        "打包完成 · {} ({size_kb} KB)",
        dest_archive.display()
    ));

    Ok(StepOutcome {
        artifacts: vec![ArtifactRecord {
            name: art_name,
            path: path_str,
            bytes,
            size_kb,
            sha256,
            md5,
        }],
        exit_code: Some(0),
        ..Default::default()
    })
}
