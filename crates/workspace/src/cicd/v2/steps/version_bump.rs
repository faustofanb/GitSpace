//! 显式可选的版本号升位步骤（支持 `manifest.config.ts` 与标准 JSON manifest）。
//! 默认关闭 (`enabled: false`)；若开启 `auto_commit_push`，强制双重核对
//! `allow_ci_git_push` 与 `!manual_protected`，绝不越权提交或推送。

use super::{StepExecCtx, StepOutcome};
use crate::cicd::CicdRunMode;
use gitspace_domain::cicd::{StepSpec, VersionBumpStep, VersionFileFormat};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path},
};

/// 校验版本文件相对路径，严禁绝对路径或 `..` 路径穿越。
fn validate_rel_file_path(raw: &str) -> io::Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "版本文件路径不能为空",
        ));
    }
    let p = Path::new(trimmed);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("版本文件路径必须是无 `..` 的仓内相对路径 · {trimmed}"),
        ));
    }
    Ok(trimmed)
}

/// 解析并校验 `x.y.z` 与整数 versionCode 的下一个递增版本。
fn compute_next_version(
    name: &str,
    code: &str,
    bump_patch: bool,
    bump_code: bool,
) -> io::Result<(String, String)> {
    let next_name = if bump_patch {
        let parts: Vec<&str> = name.trim().split('.').collect();
        if parts.len() != 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("versionName 不是 x.y.z 格式：{name}"),
            ));
        }
        let major = parts[0].parse::<u64>().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, format!("无效主版本号：{name}"))
        })?;
        let minor = parts[1].parse::<u64>().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, format!("无效次版本号：{name}"))
        })?;
        let patch = parts[2].parse::<u64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("无效补丁版本号：{name}"),
            )
        })?;
        format!("{major}.{minor}.{}", patch + 1)
    } else {
        name.trim().to_owned()
    };
    let next_code = if bump_code {
        let num = code.trim().parse::<u64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("versionCode 不是整数：{code}"),
            )
        })?;
        (num + 1).to_string()
    } else {
        code.trim().to_owned()
    };
    Ok((next_name, next_code))
}

/// 在 `manifest.config.ts` 中定位唯一 `'versionName'` / `"versionName"` 与 `versionCode` 赋值行并提取值。
fn extract_ts_field(text: &str, key: &str) -> io::Result<(usize, usize, String)> {
    let mut hits = Vec::new();
    let mut offset = 0usize;
    let needle_single = format!("'{key}'");
    let needle_double = format!("\"{key}\"");
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let leading_ws = line.len() - trimmed.len();
        let key_len = if trimmed.starts_with(&needle_single) {
            Some(needle_single.len())
        } else if trimmed.starts_with(&needle_double) {
            Some(needle_double.len())
        } else {
            None
        };
        if let Some(klen) = key_len {
            let after_key_pos = leading_ws + klen;
            let after_key = &line[after_key_pos..];
            if let Some(colon_rel) = after_key.find(':') {
                let after_colon_pos = after_key_pos + colon_rel + 1;
                let after_colon = &line[after_colon_pos..];
                let rhs = after_colon.trim_start();
                let rhs_ws = after_colon.len() - rhs.len();
                let open_q_pos = after_colon_pos + rhs_ws;
                if let Some(q) = rhs.chars().next()
                    && matches!(q, '\'' | '"')
                {
                    let val_start_in_line = open_q_pos + q.len_utf8();
                    let inner = &line[val_start_in_line..];
                    if let Some(end_q_rel) = inner.find(q) {
                        let val_end_in_line = val_start_in_line + end_q_rel;
                        let val = &line[val_start_in_line..val_end_in_line];
                        hits.push((
                            offset + val_start_in_line,
                            offset + val_end_in_line,
                            val.to_owned(),
                        ));
                    }
                }
            }
        }
        offset += line.len();
    }
    if hits.len() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "manifest.config.ts 必须恰好包含一个 {key}，实际发现 {} 个",
                hits.len()
            ),
        ));
    }
    Ok(hits.remove(0))
}

/// 只读读取版本文件中的 `(versionName, versionCode)`。
pub(in crate::cicd::v2) fn read_version_readonly(
    work_dir: &Path,
    spec: &VersionBumpStep,
) -> io::Result<(String, String)> {
    let rel = validate_rel_file_path(&spec.file_path)?;
    let target = work_dir.join(rel);
    if !target.symlink_metadata()?.is_file()
        || !target.canonicalize()?.starts_with(work_dir.canonicalize()?)
    {
        return Err(io::Error::other(
            "版本文件不可越过所选工作目录或指向符号链接",
        ));
    }
    let text = fs::read_to_string(&target)?;
    match spec.format {
        VersionFileFormat::UniAppManifestTs => {
            let (_, _, vname) = extract_ts_field(&text, "versionName")?;
            let (_, _, vcode) = extract_ts_field(&text, "versionCode")?;
            Ok((vname, vcode))
        }
        VersionFileFormat::JsonManifest => {
            let json: Value = serde_json::from_str(&text).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("JSON 解析失败 · {e}"))
            })?;
            let vname = json
                .pointer("/version/name")
                .or_else(|| json.get("versionName"))
                .or_else(|| json.get("version").filter(|v| v.is_string()))
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "缺少版本名字段"))?
                .to_owned();
            let vcode = json
                .pointer("/version/code")
                .or_else(|| json.get("versionCode"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .filter(|s| !s.is_empty())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "缺少版本码字段"))?;
            Ok((vname, vcode))
        }
    }
}

/// 原子写回文件内容（重命名失败时清理临时文件）。
fn write_atomic(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("目标路径缺少父目录"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// 执行 `VersionBump` 步骤（推送动作严格双闸门校验）。
pub(super) fn run_version_bump(
    ctx: &mut StepExecCtx<'_>,
    _step: &StepSpec,
    spec: &VersionBumpStep,
) -> io::Result<StepOutcome> {
    if spec.auto_commit_push {
        if ctx.manual_protected {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "当前处于人工验收保护期，已拦截自动提交并推送版本升位",
            ));
        }
        if !ctx.allow_ci_git_push {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "未授权流水线自动推送（请在「配置 → 执行器与策略」显式开启允许 CI/CD 推送，或关闭本步骤的自动提交推送）",
            ));
        }
    }

    let rel_path = validate_rel_file_path(&spec.file_path)?;
    let file_path = ctx.work_dir.join(rel_path);
    let (cur_name, cur_code) = read_version_readonly(&ctx.work_dir, spec)?;
    let (next_name, next_code) =
        compute_next_version(&cur_name, &cur_code, spec.bump_patch, spec.bump_code)?;

    let mut outputs = BTreeMap::new();
    outputs.insert("prev_version_name".into(), cur_name.clone());
    outputs.insert("prev_version_code".into(), cur_code.clone());
    outputs.insert("version_name".into(), next_name.clone());
    outputs.insert("version_code".into(), next_code.clone());
    ctx.expr_ctx.version_name = Some(next_name.clone());
    ctx.expr_ctx.version_code = Some(next_code.clone());

    if ctx.mode == CicdRunMode::DryRun {
        ctx.emit(format!(
            "预演版本升位：{cur_name}/{cur_code} → {next_name}/{next_code}（自动提交推送：{}）",
            if spec.auto_commit_push {
                "开启"
            } else {
                "关闭"
            }
        ));
        return Ok(StepOutcome {
            outputs_public: outputs,
            exit_code: Some(0),
            ..Default::default()
        });
    }

    let original = fs::read_to_string(&file_path)?;
    let updated = match spec.format {
        VersionFileFormat::UniAppManifestTs => {
            let mut text = original;
            // 先替换位置靠后字段避免偏移失效
            let (s1, e1, _) = extract_ts_field(&text, "versionName")?;
            let (s2, e2, _) = extract_ts_field(&text, "versionCode")?;
            if s1 > s2 {
                text.replace_range(s1..e1, &next_name);
                text.replace_range(s2..e2, &next_code);
            } else {
                text.replace_range(s2..e2, &next_code);
                text.replace_range(s1..e1, &next_name);
            }
            text
        }
        VersionFileFormat::JsonManifest => {
            let mut val: Value = serde_json::from_str(&original).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("JSON 解析失败 · {e}"))
            })?;
            if let Some(obj) = val.get_mut("version").and_then(Value::as_object_mut) {
                obj.insert("name".into(), Value::String(next_name.clone()));
                obj.insert("code".into(), Value::String(next_code.clone()));
            } else if let Some(obj) = val.as_object_mut() {
                if obj.contains_key("versionName") {
                    obj.insert("versionName".into(), Value::String(next_name.clone()));
                } else {
                    obj.insert("version".into(), Value::String(next_name.clone()));
                }
                obj.insert("versionCode".into(), Value::String(next_code.clone()));
            }
            serde_json::to_string_pretty(&val)
                .map_err(|e| io::Error::other(format!("序列化 JSON 失败 · {e}")))?
        }
    };
    write_atomic(&file_path, &updated)?;
    // 写后强制回读核验
    let (check_name, check_code) = read_version_readonly(&ctx.work_dir, spec)?;
    if check_name != next_name || check_code != next_code {
        return Err(io::Error::other(format!(
            "版本文件写入后校验失败：期望 {next_name}/{next_code}，实际 {check_name}/{check_code}"
        )));
    }
    ctx.emit(format!(
        "已更新版本文件 {}：{cur_name}/{cur_code} → {next_name}/{next_code}",
        spec.file_path
    ));

    if spec.auto_commit_push {
        let msg = ctx.eval_str(&spec.commit_message_template)?;
        let branch = ctx.expr_ctx.git.branch.clone();
        if branch.trim().is_empty() || branch == "HEAD" || branch == "游离" {
            return Err(io::Error::other("游离 HEAD 状态禁止自动提交推送版本号"));
        }
        let remote = ctx
            .job
            .repo_binding
            .as_ref()
            .map(|b| b.remote_name.as_str())
            .unwrap_or("origin");
        gitspace_git::cicd::commit_and_push_single_file(
            &ctx.work_dir,
            rel_path,
            &msg,
            remote,
            &branch,
            Some(ctx.cancel.as_ref()),
        )?;
        ctx.emit(format!("已提交并推送版本升位至 {remote}/{branch}：{msg}"));
    }

    Ok(StepOutcome {
        outputs_public: outputs,
        exit_code: Some(0),
        ..Default::default()
    })
}
