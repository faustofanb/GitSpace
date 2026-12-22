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

/// 读取归档或目录内的指定 JSON 文件。
fn read_json_entry(path: &std::path::Path, entry: &str) -> io::Result<Value> {
    let clean = entry.trim().trim_start_matches("./");
    let raw = if path.is_dir() {
        let p = path.join(clean);
        if !p.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("产物目录缺少 JSON 入口 · {clean}"),
            ));
        }
        fs::read_to_string(p)?
    } else {
        let out = Command::new("unzip")
            .args(["-p"])
            .arg(path)
            .arg(clean)
            .output()
            .map_err(|e| io::Error::other(format!("无法读取归档内 {clean} · {e}")))?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "归档缺少或无法读取 JSON 入口 · {clean}"
            )));
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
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
        let json_val = read_json_entry(&ver.path, json_entry)?;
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
