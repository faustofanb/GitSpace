//! 人工审批闸门与本地兼容脚本 / `mise` 任务步骤执行器。

use super::{StepExecCtx, StepOutcome};
use crate::cicd::{
    CicdRunMode, execute_mise_task, process::run_streaming_cmd, v2::migrate::toolchain_v2_to_v1,
};
use gitspace_domain::cicd::{ApprovalGateStep, ConnectionKind, LocalScriptStep};
use std::io;

/// 执行 `ApprovalGate` 人工审批闸门。
pub(super) fn run_approval_gate(
    ctx: &mut StepExecCtx<'_>,
    spec: &ApprovalGateStep,
) -> io::Result<StepOutcome> {
    if ctx.mode == CicdRunMode::DryRun {
        ctx.emit(format!("预演审批闸门：{}", spec.message));
        return Ok(StepOutcome::default());
    }
    if spec.require_in_production_only && !ctx.env.production {
        ctx.emit("非正式环境自动放行审批闸门");
        return Ok(StepOutcome::default());
    }
    if ctx.manual_protected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "当前处于人工验收保护期，审批闸门已拦截真实发布",
        ));
    }
    if !ctx.approval_granted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("等待人工批准后方可继续：{}", spec.message),
        ));
    }
    ctx.emit("人工审批已确认通过，继续执行下游步骤");
    Ok(StepOutcome {
        exit_code: Some(0),
        ..Default::default()
    })
}

/// 执行 `LocalScript`（兼容外部独立脚本或本地 `mise` 任务）。
pub(super) fn run_local_script(
    ctx: &mut StepExecCtx<'_>,
    spec: &LocalScriptStep,
) -> io::Result<StepOutcome> {
    let tc = toolchain_v2_to_v1(&ctx.runner.toolchain);
    let scrubber = ctx.current_scrubber();

    if let Some(ref task_name) = spec.mise_task
        && !task_name.trim().is_empty()
    {
        if ctx.mode == CicdRunMode::DryRun {
            ctx.emit(format!(
                "预演 mise 任务（跳过实际执行）：mise run {task_name} {}",
                spec.args.join(" ")
            ));
            return Ok(StepOutcome {
                exit_code: Some(0),
                ..Default::default()
            });
        }
        super::ensure_deploy_authorized(ctx, "本地 mise 任务执行")?;
        let mut extra_args = Vec::new();
        for a in &spec.args {
            extra_args.push(ctx.eval_str(a)?);
        }
        ctx.emit(format!(
            "运行 mise 任务 · {task_name} {}",
            extra_args.join(" ")
        ));
        let mise_log_root = ctx
            .cache_root
            .parent()
            .unwrap_or(ctx.cache_root)
            .join("mise-logs");
        let res = execute_mise_task(
            &ctx.work_dir,
            task_name.trim(),
            &extra_args,
            &mise_log_root,
            ctx.runner.keep_logs.max(1),
            ctx.manual_protected,
            &scrubber,
            &tc,
            ctx.cancel,
            &|line| ctx.emit(line),
        )?;
        if res.exit_code != 0 {
            return Err(io::Error::other(format!(
                "mise 任务 {task_name} 失败（退出码 {}）",
                res.exit_code
            )));
        }
        return Ok(StepOutcome {
            exit_code: Some(0),
            ..Default::default()
        });
    }

    let (script_path, default_args) = if let Some(ref p) = spec.script_path
        && !p.trim().is_empty()
    {
        (ctx.eval_str(p)?, Vec::new())
    } else if let Some(ref cid) = spec.connection_id
        && let Some(conn) = ctx.env.find_connection(cid)
        && let ConnectionKind::LocalScript(ls) = &conn.kind
    {
        (ls.script_path.clone(), ls.default_args.clone())
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "本地脚本步骤未配置脚本路径或连接档案",
        ));
    };

    let mut argv = vec![script_path];
    let raw_args = if !spec.args.is_empty() {
        &spec.args
    } else {
        &default_args
    };
    let mut has_dry_run_flag = false;
    for a in raw_args {
        if a.contains("{dry_run_flag}") || a.contains("dry_run_flag") && a.contains("${{") {
            has_dry_run_flag = true;
        }
        let exp = ctx.eval_str(a)?;
        if (a == "{dry_run_flag}" || a.trim() == "${{ dry_run_flag }}") && exp.is_empty() {
            continue;
        }
        argv.push(exp);
    }

    if ctx.mode == CicdRunMode::DryRun && (!has_dry_run_flag || ctx.manual_protected) {
        ctx.emit(format!("预演本地脚本（跳过实际执行）：{}", argv.join(" ")));
        return Ok(StepOutcome {
            exit_code: Some(0),
            ..Default::default()
        });
    }
    super::ensure_deploy_authorized(ctx, "本地发布脚本执行")?;

    let resources = crate::cicd::CicdResources {
        build_jobs: ctx.runner.build_jobs,
        upload_jobs: ctx.runner.upload_jobs,
        build_workers: ctx.runner.build_workers,
        node_heap_mb: ctx.runner.node_heap_mb,
        jvm_heap_mb: ctx.runner.jvm_heap_mb,
        background_nice: ctx.runner.background_nice,
        use_cache: ctx.runner.use_cache,
    };
    ctx.emit(format!("执行本地脚本 · {}", argv.join(" ")));
    run_streaming_cmd(
        &argv,
        &ctx.work_dir,
        &resources,
        None,
        &tc,
        ctx.extra_tool_bins,
        None,
        false,
        &scrubber,
        ctx.cancel,
        ctx.fail_abort,
        &|line| ctx.emit(line),
    )?;
    Ok(StepOutcome {
        exit_code: Some(0),
        ..Default::default()
    })
}
