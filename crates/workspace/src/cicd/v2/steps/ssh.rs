//! SSH/SCP 上传与远端部署执行步骤（复用 `cd.rs` 与运行级 `RemoteStagingGuard`）。

use super::{StepExecCtx, StepOutcome};
use crate::cicd::{
    CicdRunMode, RemoteStagingGuard,
    cd::{
        UploadItem,
        delivery::{DeliveryOptions, deliver, now_ms},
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
    if local_raw.trim().is_empty()
        || local_raw.trim_start().starts_with('-')
        || local_raw.contains([':', '\0', '\n', '\r'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("SSH 上传本地路径非法（禁止前导 `-`、冒号或控制字符）：{local_raw}"),
        ));
    }
    let local_path = PathBuf::from(&local_raw);
    let remote_staged = make_remote_staged_path(
        &server,
        &ctx.env.id,
        ctx.run_id,
        &ctx.job.id,
        spec.remote_staging_name.as_deref(),
        &local_path,
    )?;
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
    super::ensure_deploy_authorized(ctx, "SSH/SCP 上传")?;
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
        upload_log_path: None,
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
) -> io::Result<String> {
    let safe = |v: &str| {
        v.chars()
            .take(28)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    let ext = local_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|v| format!(".{}", safe(v)))
        .unwrap_or_default();
    let suffix = suffix_raw
        .filter(|s| !s.is_empty())
        .map(|v| format!("-{}", safe(v)))
        .unwrap_or_default();
    let root = server.remote_upload_dir.trim().trim_end_matches('/');
    let path = format!(
        "{root}/gitspace-{}-{}-{}-{}{suffix}{ext}",
        safe(env_id),
        safe(run_id),
        safe(job_id),
        uuid::Uuid::new_v4().simple()
    );
    crate::cicd::conf::validate_posix_remote_path(&path, "上传暂存")?;
    Ok(path)
}

/// 执行 `SshExec` 步骤（远端原子落盘 / 部署脚本调用 + 续跑自动补传 + 可选 HTTP 健康检查）。
pub(super) fn run_ssh_exec(
    ctx: &mut StepExecCtx<'_>,
    spec: &SshExecStep,
) -> io::Result<StepOutcome> {
    let (resolved_conn_id, server) = find_ssh_conn(ctx, &spec.connection_id)?;
    let began = now_ms();
    let mut staged = ctx.eval_str(&spec.remote_staged_path)?;
    let original = staged.clone();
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

    let health_url = spec
        .post_deploy_health_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(server.health_check_url.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(|s| ctx.eval_str(s))
        .transpose()?;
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
    super::ensure_deploy_authorized(ctx, "远端部署执行")?;

    let scrubber = ctx.current_scrubber();
    let creds = ctx.ssh_creds_for(&resolved_conn_id);

    if let Some(previous) = ctx.recovery {
        use gitspace_domain::cicd::{DeliveryPhase, DeliveryVerdict};
        if previous.connection_id != resolved_conn_id
            || previous.target != spec.target_key
            || previous.policy != spec.delivery
        {
            return Err(io::Error::other("恢复目标、策略或连接不一致"));
        }
        let mut receipt = previous.clone();
        let started_ms = now_ms();
        let (name, result) = match previous.verdict() {
            DeliveryVerdict::HealthFailed => {
                let url = health_url.ok_or_else(|| io::Error::other("健康检查已移除，请复核"))?;
                let result = wait_for_http_health(
                    &url,
                    server.health_timeout_secs,
                    ctx.cd_tools,
                    ctx.cancel,
                    &|l| ctx.emit(l),
                );
                receipt.health_passed = Some(result.is_ok());
                ("retry_health", result)
            }
            DeliveryVerdict::CleanupBlocked => {
                let result = crate::cicd::cd::delivery::retry_upload_cleanup(
                    &server,
                    creds,
                    ctx.cd_tools,
                    &scrubber,
                    previous,
                    ctx.cancel,
                    &|l| ctx.emit(l),
                );
                if result.is_ok() {
                    receipt.warnings.clear();
                }
                ("retry_cleanup_upload", result)
            }
            _ => return Err(io::Error::other("不可盲目重放部署")),
        };
        receipt.phases.push(DeliveryPhase {
            name: name.into(),
            identity: if name == "retry_health" {
                "local"
            } else {
                "ssh"
            }
            .into(),
            started_ms,
            elapsed_ms: now_ms().saturating_sub(started_ms),
            code: Some(i32::from(result.is_err())),
            side_effect: name != "retry_health",
            ..Default::default()
        });
        receipt.failed_phase = result.is_err().then(|| name.to_owned());
        receipt.cancelled = result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::Interrupted);
        receipt.error = result.err().map(|e| scrubber.scrub(&e.to_string()));
        ctx.emit(format!("复用此前部署，仅执行 {name} · {}", receipt.label()));
        return Ok(StepOutcome {
            exit_code: receipt.main_code,
            delivery: Some(receipt),
            ..Default::default()
        });
    }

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
        let recorded = ctx
            .expr_ctx
            .job_artifacts
            .values()
            .flat_map(|a| a.values())
            .find(|a| a.path == fb_raw)
            .and_then(|a| a.sha256.as_deref());
        if recorded != Some(crate::cicd::archive::file_sha256(&fb_path)?.as_str()) {
            return Err(io::Error::other("补传制品摘要不符或缺少历史证据，禁止上传"));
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
        )?;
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
            upload_log_path: None,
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

    let guard = ctx
        .staging_guards
        .lock()
        .map_err(|_| io::Error::other("暂存守卫锁异常"))?
        .get(&resolved_conn_id)
        .cloned();
    let is_owned = ctx
        .live_staged_paths
        .lock()
        .map_err(|_| io::Error::other("暂存路径锁异常"))?
        .remove(&staged);
    if !staged.is_empty() && !is_owned && spec.remote_staged_path.contains("remote_staged") {
        return Err(io::Error::other(
            "历史暂存未核验，须先重跑上传或配置可信补传制品",
        ));
    }
    if staged != original && !original.is_empty() {
        for (arg, template) in args_ov.iter_mut().zip(&spec.remote_script_args) {
            if *arg == original || template.contains("remote_staged") {
                *arg = arg.replace(&original, &staged);
            }
        }
    }
    let source = guard.as_ref().and_then(|g| g.source(&staged));
    if is_owned && source.is_none() {
        return Err(io::Error::other("暂存路径与上传连接不一致"));
    }
    let prepared = now_ms();
    let (mut receipt, _) = deliver(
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
        None,
        ctx.cancel,
        &|line| ctx.emit(line),
        DeliveryOptions {
            policy: &spec.delivery,
            owner: guard.as_deref().filter(|_| is_owned),
            connection: &resolved_conn_id,
            artifact_name: source.as_ref().map(|(name, _)| name.as_str()),
        },
    )?;
    receipt.phases.insert(
        0,
        gitspace_domain::cicd::DeliveryPhase {
            name: if original != staged {
                "reupload"
            } else {
                "resolve"
            }
            .into(),
            identity: "local".into(),
            started_ms: began,
            elapsed_ms: prepared.saturating_sub(began),
            code: Some(0),
            side_effect: original != staged,
            ..Default::default()
        },
    );
    receipt.health_required = health_url.is_some();
    if receipt.main_code == Some(0)
        && let Some(url) = health_url
    {
        let started_ms = now_ms();
        let health = wait_for_http_health(
            &url,
            server.health_timeout_secs,
            ctx.cd_tools,
            ctx.cancel,
            &|line| ctx.emit(format!("[健康检查] {line}")),
        );
        receipt.health_passed = Some(health.is_ok());
        receipt.phases.push(gitspace_domain::cicd::DeliveryPhase {
            name: "health".into(),
            identity: "local".into(),
            started_ms,
            elapsed_ms: now_ms().saturating_sub(started_ms),
            code: Some(i32::from(health.is_err())),
            ..Default::default()
        });
        if let Err(e) = health {
            receipt.cancelled = e.kind() == io::ErrorKind::Interrupted;
            receipt.failed_phase = Some("health".into());
            receipt.error = Some(scrubber.scrub(&e.to_string()));
        }
    }
    ctx.emit(receipt.label());
    Ok(StepOutcome {
        exit_code: receipt.main_code,
        delivery: Some(receipt),
        ..Default::default()
    })
}
