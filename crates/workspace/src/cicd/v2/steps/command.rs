//! 结构化本地命令执行步骤（复用工具链/mise、进程组取消、内容指纹缓存与 `GITSPACE_OUTPUT` 回传）。

use super::{StepExecCtx, StepOutcome};
use crate::cicd::{
    CicdResources, CicdRunMode, CicdTargetConfig,
    cache::{compute_build_cache_key, restore_cached_artifact, store_cached_artifact},
    process::{resolve_js_preflight_commands, run_streaming_cmd, run_streaming_cmd_with_env},
    v2::migrate::toolchain_v2_to_v1,
};
use gitspace_domain::cicd::CommandStep;
use std::{
    collections::BTreeMap,
    io,
    path::{Component, PathBuf},
};

/// 执行 `Command` 步骤。
pub(super) fn run_command(
    ctx: &mut StepExecCtx<'_>,
    spec: &CommandStep,
) -> io::Result<StepOutcome> {
    if spec.argv.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "命令步骤 argv 不能为空",
        ));
    }
    let cwd = if let Some(ref rel) = spec.cwd_rel
        && !rel.trim().is_empty()
    {
        let p = PathBuf::from(ctx.eval_str(rel)?);
        if p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "命令步骤 cwd_rel 须为工作目录内的安全相对路径（禁止绝对路径或 `..`）",
            ));
        }
        let work_canon = std::fs::canonicalize(&ctx.work_dir)?;
        let joined = ctx.work_dir.join(p);
        let joined_canon = std::fs::canonicalize(&joined).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("命令步骤工作目录不可用（{}）· {e}", joined.display()),
            )
        })?;
        if !joined_canon.starts_with(&work_canon) || !joined_canon.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "命令步骤 cwd_rel 越出工作目录边界（拒绝符号链接逃逸）",
            ));
        }
        joined_canon
    } else {
        ctx.work_dir.clone()
    };

    let mut expanded_argv = Vec::with_capacity(spec.argv.len());
    for a in &spec.argv {
        expanded_argv.push(ctx.eval_str(a)?);
    }
    let mut expanded_pre = Vec::with_capacity(spec.pre_cmd.len());
    for a in &spec.pre_cmd {
        expanded_pre.push(ctx.eval_str(a)?);
    }

    let workers = spec.workers_override.unwrap_or(ctx.runner.build_workers);
    let preparation = resolve_js_preflight_commands(&cwd, &expanded_argv, &expanded_pre, workers);
    if ctx.mode == CicdRunMode::DryRun {
        for (label, argv) in &preparation {
            ctx.emit(format!("预演 · {label} · {}", argv.join(" ")));
        }
        ctx.emit(format!(
            "预演命令（cwd={}）：{}",
            cwd.display(),
            expanded_argv.join(" ")
        ));
        return Ok(StepOutcome::default());
    }

    let resources = CicdResources {
        build_jobs: ctx.runner.build_jobs,
        upload_jobs: ctx.runner.upload_jobs,
        build_workers: ctx.runner.build_workers,
        node_heap_mb: ctx.runner.node_heap_mb,
        jvm_heap_mb: ctx.runner.jvm_heap_mb,
        background_nice: ctx.runner.background_nice,
        use_cache: ctx.runner.use_cache,
    };
    let tc = toolchain_v2_to_v1(&ctx.runner.toolchain);
    let target_hint = CicdTargetConfig {
        id: ctx.job.id.clone(),
        label: ctx.job.name.clone(),
        repo_rel: ctx
            .job
            .repo_binding
            .as_ref()
            .map(|b| b.repo_rel.clone())
            .unwrap_or_default(),
        enabled: true,
        build_cmd: expanded_argv.clone(),
        artifact_path: spec.cache_artifact_path.clone().unwrap_or_default(),
        verify_archive: false,
        extra_label: None,
        extra_enabled: false,
        extra_requires_primary: false,
        extra_build_cmd: Vec::new(),
        extra_artifact_path: String::new(),
        deploy_target_key: ctx.job.id.clone(),
        deploy_cmd_override: Vec::new(),
        dev_branch: None,
        remote_name: "origin".into(),
        reusable_deploy_dir: None,
        package_as_zip: false,
        verify_required_entry: None,
        verify_entry_pattern: None,
        forbid_symlinks: false,
        use_build_cache: spec.use_cache,
        workers_override: spec.workers_override,
        node_heap_override_mb: spec.node_heap_override_mb,
        background_io_override: spec.background_io_override,
        remote_dest_path: None,
        remote_script_override: None,
        remote_script_args_override: Vec::new(),
        post_deploy_health_url: None,
        pull_before_primary_build: None,
        pre_build_cmd: expanded_pre.clone(),
        dirty_branch_policy: None,
        deploy_stage: crate::cicd::DeployStage::Auto,
        deploy_order: 0,
        deploy_depends_on: Vec::new(),
        build_depends_on: Vec::new(),
    };

    // 检查纯 Rust 内容指纹缓存
    let cache_enabled = ctx.runner.use_cache
        && spec.use_cache
        && spec
            .cache_artifact_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty() && !p.contains('*'));
    let cache_key = if cache_enabled {
        compute_build_cache_key(
            &cwd,
            &ctx.job.id,
            &expanded_pre,
            &expanded_argv,
            spec.cache_artifact_path.as_deref().unwrap_or_default(),
        )
        .ok()
    } else {
        None
    };
    if let Some(ref key) = cache_key
        && let Some(ref pat) = spec.cache_artifact_path
    {
        let pat_path = PathBuf::from(pat.trim());
        if pat_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("缓存产物路径禁止包含 `..` · {pat}"),
            ));
        }
        let dest = if pat_path.is_absolute() {
            pat_path
        } else {
            cwd.join(pat_path)
        };
        if restore_cached_artifact(ctx.cache_root, key, &dest) {
            ctx.emit(format!(
                "命中构建缓存，已还原至 {}，跳过命令执行",
                dest.display()
            ));
            let mut outputs_public = BTreeMap::new();
            outputs_public.insert("artifact_path".into(), dest.display().to_string());
            return Ok(StepOutcome {
                outputs_public,
                cache_hit: true,
                exit_code: Some(0),
                ..Default::default()
            });
        }
    }

    let scrubber = ctx.current_scrubber();
    for (desc, pre_argv) in preparation {
        ctx.emit(format!("{desc} · {}", pre_argv.join(" ")));
        run_streaming_cmd(
            &pre_argv,
            &cwd,
            &resources,
            Some(&target_hint),
            &tc,
            ctx.extra_tool_bins,
            None,
            true,
            &scrubber,
            ctx.cancel,
            ctx.fail_abort,
            &|line| ctx.emit(line),
        )?;
    }

    // 临时创建输出回传文件（若命令主动写入 KEY=VALUE，则回传至 step.outputs）
    let out_file = tempfile::NamedTempFile::new().ok();
    let mut final_env = BTreeMap::new();
    for (k, v) in &spec.env {
        let ev = ctx.eval_str(v)?;
        crate::repo_ops::validate_env_entry(k, &ev).map_err(io::Error::other)?;
        final_env.insert(k.clone(), ev);
    }
    if let Some(ref f) = out_file {
        final_env.insert("GITSPACE_OUTPUT".into(), f.path().display().to_string());
    }
    ctx.emit(format!("执行命令 · {}", expanded_argv.join(" ")));
    run_streaming_cmd_with_env(
        &expanded_argv,
        &cwd,
        &resources,
        Some(&target_hint),
        &tc,
        ctx.extra_tool_bins,
        Some(&final_env),
        None,
        true,
        &ctx.current_scrubber(),
        ctx.cancel,
        ctx.fail_abort,
        &|line| ctx.emit(line),
    )?;

    let mut outputs_public = BTreeMap::new();
    if let Some(ref f) = out_file
        && let Ok(bytes) = crate::registry::read_regular(f.path(), 1024 * 1024)
    {
        let text = String::from_utf8_lossy(&bytes);
        for raw in text.lines() {
            if let Some((k, v)) = raw.split_once('=')
                && !k.trim().is_empty()
            {
                outputs_public.insert(k.trim().to_owned(), v.trim().to_owned());
            }
        }
    }

    // 直接复用构前计算的缓存键保存产物，避免对大仓库重复执行全量文件指纹扫描。
    if let Some(ref key) = cache_key
        && let Some(ref pat) = spec.cache_artifact_path
        && let Ok(art_path) = crate::cicd::archive::resolve_artifact(&cwd, pat)
    {
        let _ = store_cached_artifact(ctx.cache_root, key, &art_path);
    }

    Ok(StepOutcome {
        outputs_public,
        exit_code: Some(0),
        ..Default::default()
    })
}
