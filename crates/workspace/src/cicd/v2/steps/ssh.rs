//! SSH/SCP 上传与远端部署执行步骤（复用 `cd.rs` 与运行级 `RemoteStagingGuard`）。

use super::{StepExecCtx, StepOutcome};
use crate::cicd::{
    CicdRunMode, RemoteStagingGuard,
    cd::{
        UploadItem, deploy_remote_target_with_tail, describe_remote_failure,
        upload_artifacts_parallel_with_policy, wait_for_http_health,
    },
    v2::migrate::ssh_v2_to_v1,
};
use gitspace_domain::cicd::{ConnectionKind, SshExecStep, SshUploadStep};
use std::{collections::BTreeMap, io, path::PathBuf, sync::Arc};

/// 查找环境内指定的 SSH 主机连接并投影为 `(解析后的 conn_id, v1 ServerSshConfig)`。
fn find_ssh_conn(
    ctx: &StepExecCtx<'_>,
    conn_id: &str,
) -> io::Result<(String, crate::cicd::ServerSshConfig)> {
    let conn = if conn_id.trim().is_empty() {
        ctx.env.first_ssh().map(|(c, _)| c)
    } else {
        ctx.env.find_connection(conn_id)
    }
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "当前环境「{}」未找到 SSH 连接档案「{conn_id}」",
                ctx.env.name
            ),
        )
    })?;
    match &conn.kind {
        ConnectionKind::SshHost(spec) => Ok((conn.id.clone(), ssh_v2_to_v1(spec))),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "连接「{}」类型为 {}，不是 SSH 主机",
                conn.name,
                other.label()
            ),
        )),
    }
}

/// 执行 `SshUpload` 步骤，输出 `remote_staged` 至 `step.outputs`。
pub(super) fn run_ssh_upload(
    ctx: &mut StepExecCtx<'_>,
    spec: &SshUploadStep,
) -> io::Result<StepOutcome> {
    let (resolved_conn_id, server) = find_ssh_conn(ctx, &spec.connection_id)?;
    let local_raw = ctx.eval_str(&spec.local_path)?;
    let local_path = PathBuf::from(&local_raw);
    let ext = local_path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    let safe_jid: String = ctx
        .job
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let upload_root = server.remote_upload_dir.trim().trim_end_matches('/');
    let prefix = if upload_root.is_empty() {
        ""
    } else {
        upload_root
    };
    let suffix = spec
        .remote_staging_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("-{}", s.trim()))
        .unwrap_or_default();
    let remote_staged = format!(
        "{prefix}/gitspace-{}-{}-{safe_jid}{suffix}{ext}",
        ctx.env.id, ctx.run_id
    );

    if ctx.mode == CicdRunMode::DryRun {
        ctx.emit(format!(
            "预演上传：{local_raw} → {}@{}:{remote_staged}",
            server.user.trim(),
            server.host.trim()
        ));
        let mut out = BTreeMap::new();
        out.insert("remote_staged".into(), remote_staged);
        return Ok(StepOutcome {
            outputs_public: out,
            exit_code: Some(0),
            ..Default::default()
        });
    }
    if !local_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("待上传本地制品不存在 · {}", local_path.display()),
        ));
    }

    let scrubber = ctx.current_scrubber();
    let creds = ctx.ssh_creds_for(&resolved_conn_id);
    let guard_key = resolved_conn_id;
    let guard: Arc<RemoteStagingGuard> = {
        let mut map = ctx
            .staging_guards
            .lock()
            .map_err(|_| io::Error::other("暂存守卫锁异常"))?;
        Arc::clone(map.entry(guard_key).or_insert_with(|| {
            Arc::new(RemoteStagingGuard::new(
                server.clone(),
                creds.clone(),
                ctx.cd_tools.clone(),
                Arc::new(scrubber.clone()),
                server.keep_uploaded_artifact,
            ))
        }))
    };
    let item = UploadItem {
        idx: 0,
        target_id: ctx.job.id.clone(),
        repo_rel: ctx.job.id.clone(),
        local_artifact: local_path,
        remote_staged_path: remote_staged.clone(),
        upload_log_path: ctx.step_log_path.clone(),
    };
    let (ok, cancelled, _map) = upload_artifacts_parallel_with_policy(
        &[item],
        1,
        ctx.runner.background_nice,
        true,
        &server,
        creds,
        ctx.cd_tools,
        &scrubber,
        guard.as_ref(),
        ctx.cancel,
        &|_, _| {},
        &|_, _, _| {},
        &|line| ctx.emit(line),
    );
    if cancelled {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "上传已中止"));
    }
    if !ok {
        return Err(io::Error::other("SSH/SCP 上传失败，请查看步骤日志"));
    }
    if let Ok(mut live) = ctx.live_staged_paths.lock() {
        live.insert(remote_staged.clone());
    }
    let mut outputs = BTreeMap::new();
    outputs.insert("remote_staged".into(), remote_staged);
    Ok(StepOutcome {
        outputs_public: outputs,
        exit_code: Some(0),
        ..Default::default()
    })
}

/// 构造安全远端暂存路径（`SshUpload` 与续跑补传共用）。
fn make_remote_staged_path(
    server: &crate::cicd::ServerSshConfig,
    env_id: &str,
    run_id: &str,
    job_id: &str,
    suffix_raw: Option<&str>,
    local_path: &std::path::Path,
) -> String {
    let ext = local_path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    let safe_jid: String = job_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let upload_root = server.remote_upload_dir.trim().trim_end_matches('/');
    let suffix = suffix_raw
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("-{}", s.trim()))
        .unwrap_or_default();
    format!("{upload_root}/gitspace-{env_id}-{run_id}-{safe_jid}{suffix}{ext}")
}

/// 执行 `SshExec` 步骤（远端原子落盘 / 部署脚本调用 + 续跑自动补传 + 可选 HTTP 健康检查）。
pub(super) fn run_ssh_exec(
    ctx: &mut StepExecCtx<'_>,
    spec: &SshExecStep,
) -> io::Result<StepOutcome> {
    let (resolved_conn_id, server) = find_ssh_conn(ctx, &spec.connection_id)?;
    let mut staged = ctx.eval_str(&spec.remote_staged_path)?;
    let dest = spec
        .remote_dest_path
        .as_deref()
        .map(|s| ctx.eval_str(s))
        .transpose()?;
    let script_ov = spec
        .remote_script_override
        .as_deref()
        .map(|s| ctx.eval_str(s))
        .transpose()?;
    let mut args_ov = Vec::with_capacity(spec.remote_script_args.len());
    for a in &spec.remote_script_args {
        args_ov.push(ctx.eval_str(a)?);
    }

    if ctx.mode == CicdRunMode::DryRun {
        ctx.emit(format!(
            "预演远端部署：{}@{}:{} target={} staged={staged}",
            server.user.trim(),
            server.host.trim(),
            server.port,
            spec.target_key
        ));
        return Ok(StepOutcome {
            exit_code: Some(0),
            ..Default::default()
        });
    }

    let scrubber = ctx.current_scrubber();
    let creds = ctx.ssh_creds_for(&resolved_conn_id);

    // 续跑闭环：若上游暂存并非本次运行上传（如上次运行失败退出已清理 `/tmp`），则基于本地制品自动补传。
    let is_live_staged = ctx
        .live_staged_paths
        .lock()
        .is_ok_and(|set| set.contains(&staged));
    if !staged.trim().is_empty()
        && !is_live_staged
        && let Some(ref fb_tpl) = spec.fallback_local_path
        && !fb_tpl.trim().is_empty()
    {
        let fb_raw = ctx.eval_str(fb_tpl)?;
        let fb_path = PathBuf::from(&fb_raw);
        if !fb_path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "引用的远端暂存来自历史运行，且续跑回退本地制品不存在（请先重跑上游构建节点）· {}",
                    fb_path.display()
                ),
            ));
        }
        let Some(_upload_permit) = ctx
            .upload_sem
            .acquire(ctx.cancel.as_ref(), ctx.fail_abort.map(Arc::as_ref))
        else {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "等待上传配额期间已中止",
            ));
        };
        let new_staged = make_remote_staged_path(
            &server,
            &ctx.env.id,
            ctx.run_id,
            &ctx.job.id,
            Some("reupload"),
            &fb_path,
        );
        ctx.emit(format!(
            "[续跑补传] 远端暂存已过期，正在快速补传本地制品：{fb_raw} → {new_staged}"
        ));
        let guard: Arc<RemoteStagingGuard> = {
            let mut map = ctx
                .staging_guards
                .lock()
                .map_err(|_| io::Error::other("暂存守卫锁异常"))?;
            Arc::clone(map.entry(resolved_conn_id.clone()).or_insert_with(|| {
                Arc::new(RemoteStagingGuard::new(
                    server.clone(),
                    creds.clone(),
                    ctx.cd_tools.clone(),
                    Arc::new(scrubber.clone()),
                    server.keep_uploaded_artifact,
                ))
            }))
        };
        let item = UploadItem {
            idx: 0,
            target_id: ctx.job.id.clone(),
            repo_rel: ctx.job.id.clone(),
            local_artifact: fb_path,
            remote_staged_path: new_staged.clone(),
            upload_log_path: ctx.step_log_path.clone(),
        };
        let (ok, cancelled, _map) = upload_artifacts_parallel_with_policy(
            &[item],
            1,
            ctx.runner.background_nice,
            true,
            &server,
            creds,
            ctx.cd_tools,
            &scrubber,
            guard.as_ref(),
            ctx.cancel,
            &|_, _| {},
            &|_, _, _| {},
            &|line| ctx.emit(line),
        );
        if cancelled {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "续跑补传已中止"));
        }
        if !ok {
            return Err(io::Error::other(
                "续跑补传 SSH/SCP 上传失败，请查看步骤日志",
            ));
        }
        if let Ok(mut live) = ctx.live_staged_paths.lock() {
            live.insert(new_staged.clone());
        }
        staged = new_staged;
    }

    let (code, tail) = deploy_remote_target_with_tail(
        &server,
        creds,
        ctx.cd_tools,
        &scrubber,
        &ctx.env.id,
        &spec.target_key,
        &staged,
        dest.as_deref(),
        script_ov.as_deref(),
        &args_ov,
        &ctx.expr_ctx.git.branch,
        &ctx.expr_ctx.git.commit,
        ctx.step_log_path.as_deref(),
        ctx.cancel,
        &|line| ctx.emit(line),
    )?;
    if code != 0 {
        return Err(io::Error::other(describe_remote_failure(
            "远端 CD 部署",
            code,
            &tail,
        )));
    }
    let health_url = spec
        .post_deploy_health_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            server
                .health_check_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(url_tpl) = health_url {
        let url = ctx.eval_str(url_tpl)?;
        wait_for_http_health(
            &url,
            server.health_timeout_secs,
            ctx.cd_tools,
            ctx.cancel,
            &|line| ctx.emit(format!("[健康检查] {line}")),
        )?;
    }
    Ok(StepOutcome {
        exit_code: Some(0),
        ..Default::default()
    })
}
