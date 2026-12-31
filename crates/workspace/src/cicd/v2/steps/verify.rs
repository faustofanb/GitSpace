//! 制品完整性、入口特征、归档内 JSON 断言回读与 MD5/SHA-256 摘要校验步骤。

use super::{StepExecCtx, StepOutcome, evaluate_json_assertions};
use crate::cicd::{
    CicdRunMode,
    archive::{resolve_artifact, verify_and_prepare_artifact},
    v2::md5::file_md5_hex,
};
use gitspace_domain::cicd::{ArtifactExprValue, ArtifactRecord, ArtifactVerifyStep};
use serde_json::Value;
use std::{fs, io, process::Command};

/// 校验归档/目录内相对 JSON 入口名（拒绝空值、选项注入 `-` 开头、绝对路径、控制字符与 `..`）。
fn validate_json_entry(entry: &str) -> io::Result<&str> {
    use std::path::{Component, Path};
    let clean = entry.trim().trim_start_matches("./");
    if clean.is_empty()
        || clean.starts_with('-')
        || clean.contains(['\0', '\n', '\r'])
        || Path::new(clean).is_absolute()
        || Path::new(clean).components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("归档 JSON 入口路径不安全 · {entry}"),
        ));
    }
    Ok(clean)
}

/// 读取归档或目录内的指定 JSON 文件。
#[cfg(test)]
fn read_json_entry(path: &std::path::Path, entry: &str) -> io::Result<Value> {
    let never = std::sync::atomic::AtomicBool::new(false);
    read_json_entry_with_cancel(path, entry, &never)
}

/// 读取归档或目录内的指定 JSON 文件（支持取消标志、4 MiB 输出上限与超时保护）。
fn read_json_entry_with_cancel(
    path: &std::path::Path,
    entry: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<Value> {
    let clean = validate_json_entry(entry)?;
    const MAX_JSON_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
    let raw = if path.is_dir() {
        let root_canon = fs::canonicalize(path)?;
        let p = path.join(clean);
        if !p.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("产物目录缺少 JSON 入口 · {clean}"),
            ));
        }
        let p_canon = fs::canonicalize(&p)?;
        if !p_canon.starts_with(&root_canon) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("产物 JSON 入口越出产物目录边界 · {clean}"),
            ));
        }
        let meta = fs::metadata(&p_canon)?;
        if meta.len() > MAX_JSON_ENTRY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("产物 JSON 入口超过 4 MiB 上限 · {clean}"),
            ));
        }
        fs::read_to_string(p_canon)?
    } else {
        // 已在 `validate_json_entry` 严格拒绝 `-` 开头成员名，避免 Info-ZIP unzip 将其解析为选项。
        // 增加超时、取消与 4 MiB 输出上限，防御 zip bomb 与挂起。
        use std::{
            io::Read as _,
            process::Stdio,
            time::{Duration, Instant},
        };
        let mut child = Command::new("unzip")
            .args(["-p"])
            .arg(path)
            .arg(clean)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| io::Error::other(format!("无法读取归档内 {clean} · {e}")))?;
        let out_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let overflow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_handle = child.stdout.take().map(|so| {
            let b = std::sync::Arc::clone(&out_buf);
            let ov = std::sync::Arc::clone(&overflow);
            std::thread::spawn(move || {
                let mut raw = Vec::new();
                let _ = so.take(MAX_JSON_ENTRY_BYTES + 1).read_to_end(&mut raw);
                if raw.len() as u64 > MAX_JSON_ENTRY_BYTES {
                    ov.store(true, std::sync::atomic::Ordering::Release);
                    raw.truncate(MAX_JSON_ENTRY_BYTES as usize);
                }
                if let Ok(mut g) = b.lock() {
                    *g = raw;
                }
            })
        });
        let started = Instant::now();
        let status = loop {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = reader_handle {
                    let _ = h.join();
                }
                return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止归档核验"));
            }
            if let Some(st) = child.try_wait()? {
                break st;
            }
            if started.elapsed() >= Duration::from_secs(15) {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = reader_handle {
                    let _ = h.join();
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("读取归档 JSON 入口 {clean} 超时"),
                ));
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        if let Some(h) = reader_handle {
            let _ = h.join();
        }
        if overflow.load(std::sync::atomic::Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("归档 JSON 入口 {clean} 超过 4 MiB 上限"),
            ));
        }
        if !status.success() {
            return Err(io::Error::other(format!(
                "归档缺少或无法读取 JSON 入口 · {clean}"
            )));
        }
        let raw_bytes = out_buf.lock().map(|g| g.clone()).unwrap_or_default();
        String::from_utf8_lossy(&raw_bytes).into_owned()
    };
    serde_json::from_str(&raw).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("归档 JSON 入口 {clean} 解析失败 · {e}"),
        )
    })
}

/// 执行 `ArtifactVerify` 步骤。
pub(super) fn run_artifact_verify(
    ctx: &mut StepExecCtx<'_>,
    spec: &ArtifactVerifyStep,
) -> io::Result<StepOutcome> {
    let pattern = ctx.eval_str(&spec.artifact_path)?;
    let art_name = spec
        .artifact_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("primary")
        .to_owned();
    if ctx.mode == CicdRunMode::DryRun {
        ctx.expr_ctx.local_artifacts.insert(
            art_name.clone(),
            ArtifactExprValue {
                path: pattern.clone(),
                bytes: 0,
                size_kb: 0,
                sha256: Some("0".repeat(64)),
                md5: spec.compute_md5.then(|| "0".repeat(32)),
            },
        );
        ctx.emit(format!("预演校验制品：{pattern}"));
        let mut outputs_public = std::collections::BTreeMap::new();
        outputs_public.insert("artifact_path".into(), pattern);
        return Ok(StepOutcome {
            outputs_public,
            exit_code: Some(0),
            ..Default::default()
        });
    }
    let resolved = resolve_artifact(&ctx.work_dir, &pattern)?;
    let ver = verify_and_prepare_artifact(
        &resolved,
        None,
        spec.check_archive,
        spec.forbid_symlinks,
        spec.required_entry.as_deref(),
        spec.entry_pattern.as_deref(),
    )?;

    // 若配置了包内 JSON 断言，回读并严格逐条断言（用于防 WGT 携带 plus.distribute 或版本不匹配）。
    if let Some(ref json_entry) = spec.archive_json_entry
        && !json_entry.trim().is_empty()
        && !spec.json_assertions.is_empty()
    {
        let json_val = read_json_entry_with_cancel(&ver.path, json_entry, ctx.cancel)?;
        evaluate_json_assertions(&json_val, &spec.json_assertions, &|tpl| ctx.eval_str(tpl))?;
        ctx.emit(format!(
            "包内 {json_entry} 全部 {} 条断言通过",
            spec.json_assertions.len()
        ));
    }

    let md5 = if spec.compute_md5 && ver.path.is_file() {
        Some(file_md5_hex(&ver.path)?)
    } else {
        None
    };
    let size_kb = ver.bytes.div_ceil(1024);
    let path_str = ver.path.display().to_string();
    ctx.expr_ctx.local_artifacts.insert(
        art_name.clone(),
        ArtifactExprValue {
            path: path_str.clone(),
            bytes: ver.bytes,
            size_kb,
            sha256: ver.sha256.clone(),
            md5: md5.clone(),
        },
    );
    ctx.emit(format!(
        "制品校验通过 · {path_str} ({size_kb} KB{})",
        md5.as_deref()
            .map(|m| format!(", md5={}", &m[..m.len().min(8)]))
            .unwrap_or_default()
    ));

    Ok(StepOutcome {
        artifacts: vec![ArtifactRecord {
            name: art_name,
            path: path_str,
            bytes: ver.bytes,
            size_kb,
            sha256: ver.sha256,
            md5,
        }],
        exit_code: Some(0),
        ..Default::default()
    })
}

#[cfg(test)]
mod batch1_tests {
    use super::{read_json_entry, validate_json_entry};
    use std::{fs, io};

    #[test]
    fn validate_json_entry_rejects_traversal_and_flags() {
        assert!(validate_json_entry("manifest.json").is_ok());
        assert!(validate_json_entry("./sub/manifest.json").is_ok());
        assert!(validate_json_entry("").is_err());
        assert!(validate_json_entry("-x").is_err());
        assert!(validate_json_entry("../secret.json").is_err());
        assert!(validate_json_entry("/etc/passwd").is_err());
        assert!(validate_json_entry("a/b/../c.json").is_err());
        assert!(validate_json_entry("a\nb.json").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn read_json_entry_rejects_symlink_escape() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let art = dir.path().join("artifact");
        fs::create_dir(&art)?;
        let outside = dir.path().join("outside.json");
        fs::write(&outside, r#"{"ok":true}"#)?;
        std::os::unix::fs::symlink(&outside, art.join("escape.json"))?;
        assert!(read_json_entry(&art, "escape.json").is_err());
        fs::write(art.join("ok.json"), r#"{"ok":true}"#)?;
        let v = read_json_entry(&art, "ok.json")?;
        assert_eq!(v["ok"], true);
        Ok(())
    }
}
