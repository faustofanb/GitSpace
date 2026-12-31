//! 事件驱动 DAG 并发调度器（支持 `resource_group` 互斥锁、边触发条件、快速失败与断点续跑）。

use super::{
    CicdRunContextV2, JobSourceBinding,
    steps::{
        CountingSemaphore, StepExecCtx, append_line, execute_step, probe_disabled_version_bump,
    },
};
use crate::cicd::{
    CicdRunMode, DirLockGuard, EnvServerCredentials, RemoteStagingGuard, SecretScrubber,
    archive::{file_sha256, resolve_artifact},
    conf::{
        check_conf_0600, load_env_from_conf, normalize_conf_prefix, read_conf_tool_bins,
        read_external_conf,
    },
    logs::{DEPLOY_META_PREFIX, DeployMetaLine, prune_old_entries},
    now_stamp,
};
use gitspace_domain::cicd::*;
use gitspace_git::cicd::delete_temp_release_branch_safe;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// 轻量级 RAII 取消与超时看门狗（支持节点/步骤级超时，基于 `Condvar` 零延迟退出）。
struct TimeoutCancelGuard {
    child_cancel: Arc<AtomicBool>,
    timed_out: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, std::sync::Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl TimeoutCancelGuard {
    /// 构造看门狗；仅在设置超时时长时派生后台监控线程。
    fn spawn(
        parent_cancel: &Arc<AtomicBool>,
        fail_abort: Option<&Arc<AtomicBool>>,
        timeout: Option<Duration>,
    ) -> Self {
        let Some(limit) = timeout else {
            return Self {
                child_cancel: Arc::clone(parent_cancel),
                timed_out: Arc::new(AtomicBool::new(false)),
                done: Arc::new((Mutex::new(true), std::sync::Condvar::new())),
                handle: None,
            };
        };
        let child_cancel = Arc::new(AtomicBool::new(parent_cancel.load(Ordering::Acquire)));
        let timed_out = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let p_c = Arc::clone(parent_cancel);
        let f_c = fail_abort.map(Arc::clone);
        let c_c = Arc::clone(&child_cancel);
        let t_c = Arc::clone(&timed_out);
        let d_pair = Arc::clone(&done);
        let deadline = Instant::now() + limit;
        let handle = std::thread::spawn(move || {
            let (lock, cvar) = &*d_pair;
            let mut finished = match lock.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            while !*finished {
                if p_c.load(Ordering::Acquire)
                    || f_c.as_ref().is_some_and(|f| f.load(Ordering::Acquire))
                {
                    c_c.store(true, Ordering::SeqCst);
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    t_c.store(true, Ordering::SeqCst);
                    c_c.store(true, Ordering::SeqCst);
                    break;
                }
                let wait = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(100));
                let res = cvar.wait_timeout(finished, wait);
                finished = match res {
                    Ok((g, _)) => g,
                    Err(e) => e.into_inner().0,
                };
            }
        });
        Self {
            child_cancel,
            timed_out,
            done,
            handle: Some(handle),
        }
    }

    fn is_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Acquire)
    }
}

impl Drop for TimeoutCancelGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.done;
        if let Ok(mut finished) = lock.lock() {
            *finished = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 将节点 ID 清洗为安全文件名片段。
fn safe_name(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "item".into() } else { s }
}

/// 原子写入运行清单 `manifest-v2.json`（Unix `0o600`、`sync_all` 持久化）。
fn write_manifest_v2(run_dir: &Path, rec: &RunRecordV2) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| io::Error::other(format!("序列化 manifest-v2.json 失败 · {e}")))?;
    let mut temp = tempfile::NamedTempFile::new_in(run_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))?;
    }
    std::io::Write::write_all(&mut temp, &bytes)?;
    temp.as_file().sync_all()?;
    let dst = run_dir.join("manifest-v2.json");
    temp.persist(&dst).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(dir_f) = fs::File::open(run_dir) {
        let _ = dir_f.sync_all();
    }
    Ok(())
}

/// 构建环境连接字段只读表（供 `${{ connections.<id>.<field> }}` 表达式展开）。
fn build_connection_fields(env: &EnvironmentProfile) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for conn in &env.connections {
        let mut fields = BTreeMap::new();
        fields.insert("id".into(), conn.id.clone());
        fields.insert("name".into(), conn.name.clone());
        match &conn.kind {
            ConnectionKind::SshHost(s) => {
                fields.insert("host".into(), s.host.clone());
                fields.insert("port".into(), s.port.to_string());
                fields.insert("user".into(), s.user.clone());
                fields.insert("remote_app_dir".into(), s.remote_app_dir.clone());
                fields.insert("remote_upload_dir".into(), s.remote_upload_dir.clone());
                fields.insert("remote_script".into(), s.remote_script.clone());
            }
            ConnectionKind::HttpApi(h) => {
                fields.insert("base_url".into(), h.base_url.clone());
            }
            ConnectionKind::Webhook(w) => {
                fields.insert("url".into(), w.url.clone());
                fields.insert("method".into(), w.method.clone());
            }
            ConnectionKind::LocalScript(l) => {
                fields.insert("script_path".into(), l.script_path.clone());
            }
        }
        map.insert(conn.id.clone(), fields);
    }
    map
}

/// 判断指定步骤在当前运行模式下是否应当执行。
fn step_runs_in_mode(step: &StepSpec, mode: CicdRunMode) -> bool {
    let phase = step.kind.effective_phase(step.phase);
    match mode {
        CicdRunMode::DryRun | CicdRunMode::BuildAndDeploy => true,
        CicdRunMode::BuildOnly => matches!(
            phase,
            StepPhase::Preflight | StepPhase::Build | StepPhase::Verify
        ),
        CicdRunMode::DeployOnly => matches!(
            phase,
            StepPhase::Preflight | StepPhase::Verify | StepPhase::Deploy
        ),
    }
}

/// 初始化单节点内的步骤快照列表。
fn init_step_records(job: &JobSpec) -> Vec<StepRunRecord> {
    job.steps
        .iter()
        .map(|s| StepRunRecord {
            id: s.id.clone(),
            name: s.name.clone(),
            kind_label: s.kind.label().into(),
            status: if s.enabled {
                StepStatus::Pending
            } else {
                StepStatus::Skipped
            },
            ..Default::default()
        })
        .collect()
}

/// 执行完整的 v2 声明式 DAG 流水线（应在后台线程调用）。
pub fn execute_pipeline_run(
    ctx: CicdRunContextV2,
    env: EnvironmentProfile,
    pipeline: PipelineSpec,
    mode: CicdRunMode,
    job_sources: BTreeMap<String, JobSourceBinding>,
    cancel: Arc<AtomicBool>,
    on_event: &(dyn Fn(CicdRunEventV2) + Send + Sync),
) -> RunRecordV2 {
    let (run_id, started_at) = now_stamp();
    let fingerprint = super::execution_fingerprint(&pipeline, &env, &ctx.inputs);
    let mut origin = RunOrigin {
        fingerprint: Some(fingerprint.clone()),
        ..Default::default()
    };
    if let Some(prior) = &ctx.prior_run {
        origin.parent = Some(prior.run_id.clone());
        origin.reviewed = prior.origin.reviewed.clone();
        origin.root = Some(
            prior
                .origin
                .root
                .clone()
                .unwrap_or_else(|| prior.run_id.clone()),
        );
    }
    let run_log_dir = ctx.log_root.join(&run_id);
    let jobs_log_dir = run_log_dir.join("jobs");
    let steps_log_dir = run_log_dir.join("steps");
    let run_artifact_dir = ctx.artifact_root.join(&run_id);
    if let Err(e) = fs::create_dir_all(&jobs_log_dir)
        .and_then(|()| fs::create_dir_all(&steps_log_dir))
        .and_then(|()| fs::create_dir_all(&run_artifact_dir))
    {
        return RunRecordV2 {
            origin,
            schema_version: 2,
            run_id,
            pipeline_id: pipeline.id,
            pipeline_name: pipeline.name,
            started_at,
            env_id: env.id,
            env_name: env.name,
            mode_key: mode.key().into(),
            mode_label: mode.label().into(),
            passed: false,
            cancelled: false,
            jobs: Vec::new(),
            log_tail: vec![format!("初始化 CI/CD 运行日志/产物目录失败 · {e}")],
            log_dir: Some(run_log_dir.display().to_string()),
            run_log_path: None,
            artifact_dir: Some(run_artifact_dir.display().to_string()),
        };
    }
    let run_log_path = run_log_dir.join("run.log");

    let secret_bag = Arc::new(Mutex::new(Vec::<String>::new()));
    let scrubber = Arc::new(Mutex::new(SecretScrubber::default()));
    let logs_tail = Arc::new(Mutex::new(std::collections::VecDeque::<String>::new()));
    let run_log_bytes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let run_log_truncated = Arc::new(AtomicBool::new(false));
    const MAX_RUN_LOG_BYTES: usize = 8 * 1024 * 1024;

    let emit_log = |raw: String| {
        let is_footer = raw.starts_with("=== 流水线结束");
        let line = scrubber.lock().map(|s| s.scrub(&raw)).unwrap_or(raw);
        if !is_footer {
            let line_bytes = line.len() + 1;
            let after = run_log_bytes
                .fetch_add(line_bytes, Ordering::Relaxed)
                .saturating_add(line_bytes);
            if after > MAX_RUN_LOG_BYTES {
                if !run_log_truncated.swap(true, Ordering::AcqRel) {
                    let note =
                        "[WARN] 整次运行总日志已达 8 MiB 安全上限，后续非摘要行已省略".to_owned();
                    append_line(&run_log_path, &note);
                    if let Ok(mut buf) = logs_tail.lock() {
                        while buf.len() >= 1000 {
                            buf.pop_front();
                        }
                        buf.push_back(note.clone());
                    }
                    on_event(CicdRunEventV2::Log(note));
                }
                return;
            }
        }
        append_line(&run_log_path, &line);
        if let Ok(mut buf) = logs_tail.lock() {
            while buf.len() >= 1000 {
                buf.pop_front();
            }
            buf.push_back(line.clone());
        }
        on_event(CicdRunEventV2::Log(line));
    };

    // 按当前启用状态与可选子集筛选本次运行节点
    let selected_ids: BTreeSet<String> = match &ctx.only_job_ids {
        Some(only) => pipeline
            .jobs
            .iter()
            .filter(|j| only.contains(&j.id))
            .map(|j| j.id.clone())
            .collect(),
        None => pipeline
            .jobs
            .iter()
            .filter(|j| j.enabled)
            .map(|j| j.id.clone())
            .collect(),
    };
    if let Some(prior) = &ctx.prior_run {
        origin.reused = prior
            .successful_jobs()
            .filter(|j| !selected_ids.contains(&j.id))
            .cloned()
            .collect();
    }
    // 人工核验只允许跳过已在外部核对的未知部署，不能把它作为本轮成功步骤注入。
    let mut review_error = false;
    if let Some(prior) = &ctx.prior_run {
        let mut reviewed = Vec::new();
        for old in &prior.jobs {
            let Some(spec) = pipeline.jobs.iter().find(|j| j.id == old.id) else {
                continue;
            };
            if old.status == JobStatus::Passed
                || !replay_risk(spec, old)
                || selected_ids.contains(&old.id)
            {
                continue;
            }
            if ctx.approval_granted
                && manual_review_candidate(spec, old)
                && ctx
                    .review_reference
                    .as_deref()
                    .is_some_and(valid_review_reference)
            {
                reviewed.push(format!("{}/{}", prior.run_id, old.id));
            } else {
                review_error = true;
            }
        }
        if !review_error && let Some(reference) = &ctx.review_reference {
            for id in reviewed {
                origin.reviewed.insert(id, reference.clone());
            }
        }
    }
    let (pruned_jobs, ignored_deps) = prune_subgraph(&pipeline.jobs, &selected_ids);
    let active_jobs = compile_effective_jobs(&pipeline.stages, &pruned_jobs);

    let job_records = Arc::new(Mutex::new(
        active_jobs
            .iter()
            .map(|j| JobRunRecord {
                id: j.id.clone(),
                name: j.name.clone(),
                repo_rel: j
                    .repo_binding
                    .as_ref()
                    .map(|b| b.repo_rel.clone())
                    .unwrap_or_default(),
                source_label: job_sources
                    .get(&j.id)
                    .map(|s| s.source.label())
                    .unwrap_or_default(),
                status: JobStatus::Pending,
                steps: init_step_records(j),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    ));

    let emit_job = |job_idx: usize, rec: &JobRunRecord| {
        if let Ok(mut g) = job_records.lock()
            && let Some(slot) = g.get_mut(job_idx)
        {
            *slot = rec.clone();
        }
        on_event(CicdRunEventV2::Job(Box::new(rec.clone())));
    };

    let finish = |passed: bool, cancelled: bool| -> RunRecordV2 {
        let jobs = job_records.lock().map(|g| g.clone()).unwrap_or_default();
        let tail: Vec<String> = logs_tail
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default();
        let mut lineage = origin.clone();
        if let Some(prior) = &ctx.prior_run {
            // 核验或预检中断时，不能让下一轮用空步骤记录绕过上轮的防重放判断。
            lineage.review_required = prior.origin.review_required
                || prior.origin.fingerprint.as_ref() != Some(&fingerprint)
                || prior.pipeline_id != pipeline.id
                || prior.env_id != env.id
                || prior.mode_key == "dry_run" && mode != CicdRunMode::DryRun
                || pipeline.jobs.iter().any(|spec| {
                    prior.jobs.iter().any(|old| {
                        old.id == spec.id
                            && old.status != JobStatus::Passed
                            && !origin
                                .reviewed
                                .contains_key(&format!("{}/{}", prior.run_id, old.id))
                            && replay_risk(spec, old)
                    }) && !jobs.iter().any(|new| {
                        new.id == spec.id
                            && (new.status == JobStatus::Passed
                                || recoverable_delivery(spec, new).is_some())
                    })
                });
        }
        let rec = RunRecordV2 {
            origin: lineage,
            schema_version: 2,
            run_id: run_id.clone(),
            pipeline_id: pipeline.id.clone(),
            pipeline_name: pipeline.name.clone(),
            started_at: started_at.clone(),
            env_id: env.id.clone(),
            env_name: env.name.clone(),
            mode_key: mode.key().into(),
            mode_label: mode.label().into(),
            passed,
            cancelled,
            jobs,
            log_tail: tail,
            log_dir: Some(run_log_dir.display().to_string()),
            run_log_path: Some(run_log_path.display().to_string()),
            artifact_dir: Some(run_artifact_dir.display().to_string()),
        };
        if let Err(e) = write_manifest_v2(&run_log_dir, &rec) {
            emit_log(format!("[警告] 写入运行清单 manifest-v2.json 失败 · {e}"));
        }
        rec
    };

    let fail_all = |msg: String| -> RunRecordV2 {
        emit_log(format!("[预检拦截] {msg}"));
        let len = active_jobs.len();
        for i in 0..len {
            let mut rec = job_records
                .lock()
                .ok()
                .and_then(|g| g.get(i).cloned())
                .unwrap_or_default();
            rec.status = JobStatus::Failed;
            rec.error = Some(msg.clone());
            emit_job(i, &rec);
        }
        finish(false, false)
    };

    // 1. 并发锁检查
    let _lock = match DirLockGuard::acquire(ctx.lock_path.clone()) {
        Ok(g) => g,
        Err(e) => return fail_all(e.to_string()),
    };

    if let Some(prior) = ctx.prior_run.as_ref() {
        if review_error {
            return fail_all("不能跳过未核验的历史副作用，请核对部署回执及外部工单".into());
        }
        if prior.origin.review_required
            || prior.pipeline_id != pipeline.id
            || prior.env_id != env.id
            || prior.origin.fingerprint.as_ref() != Some(&fingerprint)
            || prior.mode_key == "dry_run" && mode != CicdRunMode::DryRun
        {
            return fail_all("历史配置、环境或输入不一致，或缺少原始证据，须人工复核".into());
        }
        if prior.successful_jobs().any(|j| {
            selected_ids.contains(&j.id)
                && active_jobs
                    .iter()
                    .any(|spec| spec.id == j.id && replay_risk(spec, j))
        }) {
            return fail_all("已执行成功的发布不能通过续跑重复执行".into());
        }
        for job in &active_jobs {
            if let Some(prev) = prior.jobs.iter().find(|p| p.id == job.id)
                && replay_risk(job, prev)
                && recoverable_delivery(job, prev).is_none()
            {
                return fail_all(format!(
                    "{} 已执行有副作用的步骤，禁止整节点续跑，须核验后恢复",
                    job.name
                ));
            }
        }
        let conflicts = super::check_local_versions(&pipeline, prior, &job_sources);
        if !conflicts.is_empty() {
            return fail_all(conflicts.join(" · "));
        }
        if mode == CicdRunMode::DeployOnly
            && active_jobs.iter().any(|j| {
                j.steps.iter().any(|s| {
                    s.enabled
                        && matches!(s.kind, StepKind::VersionBump(_))
                        && step_runs_in_mode(s, mode)
                })
            })
        {
            return fail_all("历史仅发布不能再次升位，请核对阶段与执行范围".into());
        }
        for j in &origin.reused {
            for a in &j.artifacts {
                if let Err(e) = super::verify_history_artifact(a) {
                    return fail_all(e.to_string());
                }
            }
        }
    } else {
        let _ = prune_old_entries(&ctx.log_root, ctx.keep_logs.max(1), "run-");
        let _ = prune_old_entries(&ctx.artifact_root, ctx.keep_runs.max(1), "run-");
    }

    // 2. 基础预检：节点非空、DAG 无环、人工验收保护拦截真实发布
    if active_jobs.is_empty() {
        return fail_all("未选中任何可执行的流水线节点".into());
    }
    let is_real_deploy = matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly);
    let has_side_effect_steps = active_jobs
        .iter()
        .flat_map(|j| j.steps.iter())
        .filter(|s| s.enabled && step_runs_in_mode(s, mode))
        .any(|s| s.kind.has_deploy_side_effect());
    if mode != CicdRunMode::DryRun
        && (is_real_deploy || has_side_effect_steps)
        && (env.production || env.require_approval)
        && !ctx.approval_granted
    {
        return fail_all("目标环境要求本次独立审批".into());
    }
    if mode != CicdRunMode::DryRun
        && (is_real_deploy || has_side_effect_steps)
        && ctx.manual_protected
    {
        return fail_all("当前处于人工验收保护期，已拦截真实发布（可使用预演或仅构建）".into());
    }
    if let Err(reason) = dag::validate_step_references(&pipeline) {
        return fail_all(reason);
    }
    let analysis = match validate_dag(&active_jobs) {
        Ok(a) => a,
        Err(e) => return fail_all(e.message),
    };

    // 3. 逐节点 Fail-Closed 静态预检（空步骤、未授权推送、缺失连接）
    for job in &active_jobs {
        let enabled_steps: Vec<&StepSpec> = job.steps.iter().filter(|s| s.enabled).collect();
        if enabled_steps.is_empty() {
            return fail_all(format!("节点「{}」没有启用任何执行步骤", job.name));
        }
        for st in enabled_steps {
            if !step_runs_in_mode(st, mode) {
                continue;
            }
            match &st.kind {
                StepKind::VersionBump(vb) if vb.auto_commit_push => {
                    if ctx.manual_protected {
                        return fail_all(format!(
                            "节点「{}」步骤「{}」开启了自动提交推送，但当前处于人工验收保护期",
                            job.name, st.name
                        ));
                    }
                    if !ctx.allow_ci_git_push {
                        return fail_all(format!(
                            "节点「{}」步骤「{}」开启了自动提交推送，但未开启「允许 CI/CD 推送」（请在配置中心授权）",
                            job.name, st.name
                        ));
                    }
                }
                StepKind::SshUpload(u) => {
                    let ok = if u.connection_id.trim().is_empty() {
                        env.first_ssh().is_some()
                    } else {
                        env.find_connection(&u.connection_id)
                            .is_some_and(|c| matches!(c.kind, ConnectionKind::SshHost(_)))
                    };
                    if !ok {
                        return fail_all(format!(
                            "节点「{}」步骤「{}」引用的 SSH 连接「{}」在环境「{}」中不存在",
                            job.name, st.name, u.connection_id, env.name
                        ));
                    }
                }
                StepKind::SshExec(x) => {
                    let ok = if x.connection_id.trim().is_empty() {
                        env.first_ssh().is_some()
                    } else {
                        env.find_connection(&x.connection_id)
                            .is_some_and(|c| matches!(c.kind, ConnectionKind::SshHost(_)))
                    };
                    if !ok {
                        return fail_all(format!(
                            "节点「{}」步骤「{}」引用的 SSH 连接「{}」在环境「{}」中不存在",
                            job.name, st.name, x.connection_id, env.name
                        ));
                    }
                }
                StepKind::HttpRequest(h) => {
                    if let Some(ref cid) = h.connection_id
                        && !cid.trim().is_empty()
                    {
                        let ok = env.find_connection(cid).is_some_and(|c| {
                            matches!(
                                c.kind,
                                ConnectionKind::HttpApi(_) | ConnectionKind::Webhook(_)
                            )
                        });
                        if !ok {
                            return fail_all(format!(
                                "节点「{}」步骤「{}」引用的 HTTP 连接「{cid}」在环境「{}」中不存在",
                                job.name, st.name, env.name
                            ));
                        }
                    } else if !h.url.trim().starts_with("http://")
                        && !h.url.trim().starts_with("https://")
                    {
                        return fail_all(format!(
                            "节点「{}」步骤「{}」既未绑定 HTTP 连接档案，也未填写完整 http(s):// URL",
                            job.name, st.name
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    // 3.5. 合并流水线输入默认值并严格校验必填输入项
    let mut effective_inputs = ctx.inputs.clone();
    for inp in &pipeline.inputs {
        let has_val = effective_inputs
            .get(&inp.key)
            .is_some_and(|v| !v.trim().is_empty());
        if !has_val
            && let Some(ref def) = inp.default_value
            && !def.trim().is_empty()
        {
            effective_inputs.insert(inp.key.clone(), def.clone());
        }
        if inp.required
            && effective_inputs
                .get(&inp.key)
                .is_none_or(|v| v.trim().is_empty())
        {
            return fail_all(format!(
                "流水线「{}」缺少必填输入参数 `{}`（{}）",
                pipeline.name, inp.key, inp.label
            ));
        }
    }

    // 4. 加载外部 0600 凭据文件至内存（按 SSH 连接档案独立加载）并注册全量脱敏
    let mut secrets_map: BTreeMap<String, String> = BTreeMap::new();
    let mut ssh_creds_by_conn: BTreeMap<String, EnvServerCredentials> = BTreeMap::new();
    let mut default_ssh_creds = EnvServerCredentials::default();
    let mut extra_tool_bins: Vec<PathBuf> = Vec::new();
    if let Some(conf_path) = env
        .credentials_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let cp = Path::new(conf_path);
        if env.require_0600
            && let Err(e) = check_conf_0600(cp)
        {
            return fail_all(e.to_string());
        }
        extra_tool_bins = read_conf_tool_bins(cp);
        let all_kv = match read_external_conf(cp, env.require_0600) {
            Ok(kv) => kv,
            Err(e) => return fail_all(format!("读取外部凭据文件失败 · {e}")),
        };
        let mut allowed_prefixes: BTreeSet<String> = BTreeSet::new();
        allowed_prefixes.insert(normalize_conf_prefix("", &env.id));
        for conn in &env.connections {
            if let ConnectionKind::SshHost(s) = &conn.kind {
                allowed_prefixes.insert(normalize_conf_prefix(&s.conf_prefix, &env.id));
            }
        }
        let other_prefixes: Vec<String> = ctx
            .other_env_prefixes
            .iter()
            .map(|p| normalize_conf_prefix(p, p))
            .filter(|p| !allowed_prefixes.contains(p))
            .collect();
        let explicit_keys: BTreeSet<&str> =
            env.secret_bindings.values().map(String::as_str).collect();
        if let Ok(mut bag) = secret_bag.lock() {
            for (k, v) in all_kv {
                let upper = k.to_ascii_uppercase();
                let looks_secret = upper.contains("PASSWORD")
                    || upper.contains("PASSWD")
                    || upper.contains("SECRET")
                    || upper.contains("TOKEN")
                    || upper.contains("PRIVATE_KEY")
                    || upper.contains("API_KEY")
                    || upper.contains("PWD")
                    || upper.contains("CREDENTIAL")
                    || upper.contains("BEARER")
                    || upper.contains("AUTH")
                    || upper.contains("COOKIE");
                if !v.is_empty() && looks_secret {
                    bag.push(v.clone());
                }
                let matches_allowed_prefix = allowed_prefixes
                    .iter()
                    .any(|p| k.starts_with(&format!("{p}_")));
                let matches_other_prefix = other_prefixes
                    .iter()
                    .any(|p| k.starts_with(&format!("{p}_")));
                let is_explicit = explicit_keys.contains(k.as_str());
                if matches_other_prefix && !matches_allowed_prefix && !is_explicit {
                    continue;
                }
                secrets_map.insert(k, v);
            }
            if let Ok(mut sc) = scrubber.lock() {
                *sc = SecretScrubber::new(bag.iter().cloned());
            }
        }
        for conn in &env.connections {
            let ConnectionKind::SshHost(s) = &conn.kind else {
                continue;
            };
            let prefix = normalize_conf_prefix(&s.conf_prefix, &env.id);
            if let Ok((_, creds)) = load_env_from_conf(cp, &prefix, env.require_0600) {
                if let Some(ref p) = creds.ssh_password
                    && !p.is_empty()
                    && let Ok(mut bag) = secret_bag.lock()
                {
                    bag.push(p.clone());
                }
                if let Some(ref p) = creds.sudo_password
                    && !p.is_empty()
                    && let Ok(mut bag) = secret_bag.lock()
                {
                    bag.push(p.clone());
                }
                ssh_creds_by_conn.insert(conn.id.clone(), creds);
            }
        }
        if let Some((first_conn, _)) = env.first_ssh()
            && let Some(first_creds) = ssh_creds_by_conn.get(&first_conn.id)
        {
            default_ssh_creds = first_creds.clone();
        }
        if let (Ok(bag), Ok(mut sc)) = (secret_bag.lock(), scrubber.lock()) {
            *sc = SecretScrubber::new(bag.iter().cloned());
        }
    }

    if !env.secret_bindings.is_empty() {
        let original = secrets_map.clone();
        for (alias, key) in &env.secret_bindings {
            let Some(value) = original.get(key).filter(|v| !v.is_empty()) else {
                return fail_all(format!("环境 {} 缺少逻辑凭据 {alias} 的映射来源", env.name));
            };
            secrets_map.insert(alias.clone(), value.clone());
            if let Ok(mut bag) = secret_bag.lock() {
                bag.push(value.clone());
            }
        }
        if let (Ok(bag), Ok(mut sc)) = (secret_bag.lock(), scrubber.lock()) {
            *sc = SecretScrubber::new(bag.iter().cloned());
        }
    }

    // 只在非预演且存在真实交付或副作用 SSH 步骤时进行远端只读预检（按 `(连接, 脚本, 目标路径)` 去重）。
    if mode != CicdRunMode::DryRun && (is_real_deploy || has_side_effect_steps) {
        let mut seen_preflights: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
        for job in &active_jobs {
            if ctx
                .prior_run
                .as_ref()
                .and_then(|p| p.jobs.iter().find(|r| r.id == job.id))
                .and_then(|r| recoverable_delivery(job, r))
                .is_some()
            {
                continue;
            }
            for step in job
                .steps
                .iter()
                .filter(|s| s.enabled && step_runs_in_mode(s, mode) && s.condition.is_none())
            {
                let StepKind::SshExec(x) = &step.kind else {
                    continue;
                };
                let conn = if x.connection_id.is_empty() {
                    env.first_ssh().map(|(c, _)| c)
                } else {
                    env.find_connection(&x.connection_id)
                };
                let Some(ConnectionProfile {
                    id,
                    kind: ConnectionKind::SshHost(host),
                    ..
                }) = conn
                else {
                    return fail_all("SSH 连接不可用".into());
                };
                let mut server = super::migrate::ssh_v2_to_v1(host);
                if x.delivery.disable_script {
                    server.remote_script.clear();
                } else if let Some(s) = x
                    .remote_script_override
                    .as_ref()
                    .filter(|s| !s.trim().is_empty())
                {
                    if s.contains("${{") {
                        continue;
                    }
                    server.remote_script = s.clone();
                }
                // 现有自定义命令只在原入口执行。这里仅构造只读检查。
                server.preflight_cmd = None;
                let creds = ssh_creds_by_conn.get(id).cloned().unwrap_or_default();
                let sc = scrubber.lock().map(|s| s.clone()).unwrap_or_default();
                let dest = x
                    .remote_dest_path
                    .as_deref()
                    .filter(|d| !d.trim().is_empty() && !d.contains("${{"));
                let pf_key = (
                    id.clone(),
                    server.remote_script.clone(),
                    dest.map(str::to_owned),
                );
                if !seen_preflights.insert(pf_key) {
                    continue;
                }
                if let Err(e) = crate::cicd::cd::preflight_delivery(
                    &server,
                    &creds,
                    &ctx.cd_tools,
                    &sc,
                    &cancel,
                    &emit_log,
                    dest,
                ) {
                    return fail_all(format!("{} / {} 远端预检未通过 · {e}", job.name, step.name));
                }
            }
        }
    }
    emit_log(format!(
        "=== 流水线「{}」· 环境「{}」· {} · 共 {} 个节点（{} 波） ===",
        pipeline.name,
        env.name,
        mode.label(),
        active_jobs.len(),
        analysis.waves.len()
    ));
    let barrier_names: Vec<String> = ordered_stages(&pipeline.stages)
        .into_iter()
        .filter(|s| s.barrier)
        .map(|s| s.name)
        .collect();
    if !barrier_names.is_empty() {
        emit_log(format!("[阶段栅栏] {}", barrier_names.join("、")));
    }
    for (jname, dep_id) in &ignored_deps {
        emit_log(format!(
            "[编排提示] 节点「{jname}」的前置依赖「{dep_id}」未在本次运行子集中（若存在上次通过记录将自动复用其产物）"
        ));
    }

    // 5. 初始化上游输出与产物（断点续跑自动复用上次已通过节点产物）
    let shared_outputs = Arc::new(Mutex::new(
        BTreeMap::<String, BTreeMap<String, String>>::new(),
    ));
    let shared_artifacts = Arc::new(Mutex::new(BTreeMap::<
        String,
        BTreeMap<String, ArtifactExprValue>,
    >::new()));
    if let Some(ref prior) = ctx.prior_run {
        for pj in prior
            .successful_jobs()
            .filter(|p| !selected_ids.contains(&p.id))
        {
            if !pj.outputs_public.is_empty()
                && let Ok(mut g) = shared_outputs.lock()
            {
                // 仅跳过由 HTTP 步骤写入且已在持久化阶段遮盖的占位值，非 HTTP 输出保持原样。
                let usable: BTreeMap<String, String> = pj
                    .outputs_public
                    .iter()
                    .filter(|(k, v)| {
                        !(v.as_str() == crate::cicd::conf::REDACTED_OUTPUT_PLACEHOLDER
                            && pj.steps.iter().any(|s| {
                                s.is_http_request()
                                    && s.outputs_public.get(*k).is_some_and(|sv| {
                                        sv == crate::cicd::conf::REDACTED_OUTPUT_PLACEHOLDER
                                    })
                            }))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if !usable.is_empty() {
                    g.insert(pj.id.clone(), usable);
                }
            }
            let mut art_map = BTreeMap::new();
            for a in &pj.artifacts {
                if Path::new(&a.path).exists() {
                    art_map.insert(
                        a.name.clone(),
                        ArtifactExprValue {
                            path: a.path.clone(),
                            bytes: a.bytes,
                            size_kb: a.size_kb,
                            sha256: a.sha256.clone(),
                            md5: a.md5.clone(),
                        },
                    );
                }
            }
            if !art_map.is_empty()
                && let Ok(mut g) = shared_artifacts.lock()
            {
                g.insert(pj.id.clone(), art_map);
            }
        }
    }

    let conn_fields = Arc::new(build_connection_fields(&env));
    let staging_guards = Arc::new(Mutex::new(
        BTreeMap::<String, Arc<RemoteStagingGuard>>::new(),
    ));
    let fail_abort = Arc::new(AtomicBool::new(false));
    let any_failed = Arc::new(AtomicBool::new(false));
    let any_cancelled = Arc::new(AtomicBool::new(false));
    let fail_fast = pipeline.fail_fast;
    let first_failed_name = Arc::new(Mutex::new(Option::<String>::None));

    // 资源互斥锁表（同 `resource_group` 的节点自动严格串行）与三池独立步骤并发信号量
    let resource_mutexes: Arc<Mutex<BTreeMap<String, Arc<Mutex<()>>>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let workdir_mutexes: Arc<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let live_staged_paths: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
    let build_jobs_lim = ctx.runner.build_jobs.clamp(1, 8);
    let upload_jobs_lim = ctx.runner.upload_jobs.clamp(1, 6);
    let deploy_jobs_lim = ctx.runner.deploy_jobs.clamp(1, 8);
    let build_sem = Arc::new(CountingSemaphore::new(build_jobs_lim));
    let upload_sem = Arc::new(CountingSemaphore::new(upload_jobs_lim));
    let deploy_sem = Arc::new(CountingSemaphore::new(deploy_jobs_lim));

    // 6. 事件驱动拓扑调度状态
    let id_to_idx: BTreeMap<String, usize> = active_jobs
        .iter()
        .enumerate()
        .map(|(i, j)| (j.id.clone(), i))
        .collect();
    // 节点外层允许更多在途线程，实际重构建/上传/部署并发严格由三池信号量独立把关。
    let max_workers = (build_jobs_lim + upload_jobs_lim + deploy_jobs_lim)
        .clamp(4, 16)
        .min(active_jobs.len())
        .max(1);
    let state_lock = Mutex::new(SchedulerState {
        statuses: vec![JobStatus::Pending; active_jobs.len()],
        completed: 0,
    });
    let state_cv = Condvar::new();

    struct SchedulerState {
        statuses: Vec<JobStatus>,
        completed: usize,
    }

    let total_jobs = active_jobs.len();
    let ssh_creds_by_conn_arc = Arc::new(ssh_creds_by_conn);
    let default_ssh_creds_arc = Arc::new(default_ssh_creds);
    let inputs_arc = Arc::new(effective_inputs);
    let secrets_arc = Arc::new(secrets_map);
    let extra_bins_arc = Arc::new(extra_tool_bins);

    std::thread::scope(|scope| {
        loop {
            let to_launch: Vec<usize> = {
                let Ok(mut st) = state_lock.lock() else {
                    break;
                };
                // 扫描可跳过节点（依赖不满足 / cancel / fail_fast）与可调度就绪节点
                loop {
                    let mut skipped_any = false;
                    for (idx, job) in active_jobs.iter().enumerate() {
                        if st.statuses[idx] != JobStatus::Pending {
                            continue;
                        }
                        // 用户取消或快速失败
                        if cancel.load(Ordering::Acquire)
                            || (fail_fast && fail_abort.load(Ordering::Acquire))
                        {
                            let is_cancel = cancel.load(Ordering::Acquire);
                            st.statuses[idx] = if is_cancel {
                                JobStatus::Cancelled
                            } else {
                                JobStatus::Skipped
                            };
                            st.completed += 1;
                            if is_cancel {
                                any_cancelled.store(true, Ordering::SeqCst);
                            }
                            let reason = if is_cancel {
                                "用户中止".into()
                            } else {
                                first_failed_name
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .map(|n| format!("因「{n}」失败已跳过（原子构建）"))
                                    .unwrap_or_else(|| "因前置或兄弟节点失败已跳过".into())
                            };
                            let mut rec = job_records
                                .lock()
                                .ok()
                                .and_then(|g| g.get(idx).cloned())
                                .unwrap_or_default();
                            rec.status = st.statuses[idx];
                            rec.error = Some(reason);
                            emit_job(idx, &rec);
                            skipped_any = true;
                            continue;
                        }
                        // 检查全部前置依赖是否进入终态及触发条件是否满足
                        let all_deps_done = job.needs.iter().all(|d| {
                            id_to_idx
                                .get(&d.job_id)
                                .is_none_or(|&di| st.statuses[di].is_terminal())
                        });
                        if !all_deps_done {
                            continue;
                        }
                        let mut blocked_reason: Option<String> = None;
                        for d in &job.needs {
                            if let Some(&di) = id_to_idx.get(&d.job_id) {
                                let ds = st.statuses[di];
                                let ok = match d.trigger {
                                    DependencyTrigger::OnSuccess => ds == JobStatus::Passed,
                                    DependencyTrigger::Always => true,
                                    DependencyTrigger::OnFailure => ds == JobStatus::Failed,
                                };
                                if !ok {
                                    blocked_reason = Some(format!(
                                        "前置节点「{}」状态为「{}」（边触发条件：{}），已跳过",
                                        active_jobs[di].name,
                                        ds.label(),
                                        d.trigger.label()
                                    ));
                                    break;
                                }
                            }
                        }
                        if let Some(reason) = blocked_reason {
                            st.statuses[idx] = JobStatus::Skipped;
                            st.completed += 1;
                            let mut rec = job_records
                                .lock()
                                .ok()
                                .and_then(|g| g.get(idx).cloned())
                                .unwrap_or_default();
                            rec.status = JobStatus::Skipped;
                            rec.error = Some(reason);
                            emit_job(idx, &rec);
                            skipped_any = true;
                        }
                    }
                    if !skipped_any {
                        break;
                    }
                }

                if st.completed >= total_jobs {
                    break;
                }

                let running_now = st
                    .statuses
                    .iter()
                    .filter(|s| **s == JobStatus::Running)
                    .count();
                let mut picked = Vec::new();
                if running_now < max_workers {
                    for (idx, job) in active_jobs.iter().enumerate() {
                        if running_now + picked.len() >= max_workers {
                            break;
                        }
                        if st.statuses[idx] != JobStatus::Pending {
                            continue;
                        }
                        let ready = job.needs.iter().all(|d| {
                            id_to_idx
                                .get(&d.job_id)
                                .is_none_or(|&di| st.statuses[di].is_terminal())
                        });
                        if ready {
                            st.statuses[idx] = JobStatus::Running;
                            picked.push(idx);
                        }
                    }
                }
                if picked.is_empty() {
                    if running_now == 0 {
                        // 安全防死锁兜底
                        break;
                    }
                    let _guard = state_cv.wait(st);
                    continue;
                }
                picked
            };

            for job_idx in to_launch {
                let job = active_jobs[job_idx].clone();
                let all_jobs_ref = &pipeline.jobs;
                let source_binding = job_sources.get(&job.id).cloned();
                let ctx_ref = &ctx;
                let env_ref = &env;
                let mode_val = mode;
                let run_id_ref = &run_id;
                let run_log_path_ref = &run_log_path;
                let jobs_log_dir_ref = &jobs_log_dir;
                let steps_log_dir_ref = &steps_log_dir;
                let run_artifact_dir_ref = &run_artifact_dir;
                let job_records_ref = &job_records;
                let state_lock_ref = &state_lock;
                let state_cv_ref = &state_cv;
                let shared_outputs_ref = &shared_outputs;
                let shared_artifacts_ref = &shared_artifacts;
                let conn_fields_ref = &conn_fields;
                let ssh_creds_map_ref = &ssh_creds_by_conn_arc;
                let default_ssh_creds_ref = &default_ssh_creds_arc;
                let inputs_ref = &inputs_arc;
                let secrets_ref = &secrets_arc;
                let extra_bins_ref = &extra_bins_arc;
                let scrubber_ref = &scrubber;
                let secret_bag_ref = &secret_bag;
                let staging_guards_ref = &staging_guards;
                let live_staged_ref = &live_staged_paths;
                let resource_mutexes_ref = &resource_mutexes;
                let workdir_mutexes_ref = &workdir_mutexes;
                let build_sem_ref = &build_sem;
                let upload_sem_ref = &upload_sem;
                let deploy_sem_ref = &deploy_sem;
                let cancel_ref = &cancel;
                let fail_abort_ref = &fail_abort;
                let any_failed_ref = &any_failed;
                let any_cancelled_ref = &any_cancelled;
                let first_failed_ref = &first_failed_name;

                scope.spawn(move || {
                    let started = Instant::now();
                    // 获取可选 resource_group 互斥锁（同名严格串行）
                    let res_mutex: Option<Arc<Mutex<()>>> =
                        job.resource_group.as_ref().and_then(|grp| {
                            let mut map = resource_mutexes_ref.lock().ok()?;
                            Some(Arc::clone(
                                map.entry(grp.clone())
                                    .or_insert_with(|| Arc::new(Mutex::new(()))),
                            ))
                        });
                    let _res_guard = res_mutex.as_ref().and_then(|m| m.lock().ok());
                    let job_log_path = jobs_log_dir_ref.join(format!("{}.log", safe_name(&job.id)));
                    let job_art_dir = run_artifact_dir_ref.join(safe_name(&job.id));
                    if let Err(e) = fs::create_dir_all(&job_art_dir) {
                        append_line(
                            &job_log_path,
                            &format!("创建任务产物目录失败 · {} · {e}", job_art_dir.display()),
                        );
                    }

                    let mut rec = job_records_ref
                        .lock()
                        .ok()
                        .and_then(|g| g.get(job_idx).cloned())
                        .unwrap_or_default();
                    rec.status = JobStatus::Running;
                    rec.log_path = Some(job_log_path.display().to_string());
                    emit_job(job_idx, &rec);

                    let max_retries = if mode_val == CicdRunMode::DryRun {
                        0
                    } else {
                        job.retry.max_retries.min(5)
                    };
                    let backoff_secs = job.retry.backoff_secs.min(300);

                    let mut job_failed = false;
                    let mut job_cancelled = false;
                    let mut job_error: Option<String> = None;
                    let mut job_outputs_pub = BTreeMap::new();
                    let mut http_output_keys: BTreeSet<String> = BTreeSet::new();
                    let mut job_artifacts_map = BTreeMap::<String, ArtifactExprValue>::new();

                    for attempt in 0..=max_retries {
                        if attempt > 0 {
                            rec.status = JobStatus::Running;
                            rec.failed_step_id = None;
                            rec.error = None;
                            rec.artifacts.clear();
                            rec.steps = init_step_records(&job);
                            job_outputs_pub.clear();
                            http_output_keys.clear();
                            job_artifacts_map.clear();
                            emit_job(job_idx, &rec);
                        }

                        let attempt_started = Instant::now();
                        let job_deadline = job
                            .timeout_secs
                            .filter(|&s| s > 0)
                            .map(|s| attempt_started + Duration::from_secs(s));

                        let mut env_vars = env_ref.vars.clone();
                        env_vars
                            .insert("ARTIFACT_OUT_DIR".into(), job_art_dir.display().to_string());
                        let initial_work_dir = source_binding
                            .as_ref()
                            .map(|s| match &s.source {
                                crate::cicd::CicdSource::CurrentCheckout { path, .. } => {
                                    path.clone()
                                }
                                _ => s.repo_root.clone(),
                            })
                            .unwrap_or_else(|| job_art_dir.clone());

                        let mut expr_ctx = ExprContext {
                            env_id: env_ref.id.clone(),
                            env_name: env_ref.name.clone(),
                            env_vars,
                            secrets: (**secrets_ref).clone(),
                            connections: (**conn_fields_ref).clone(),
                            inputs: (**inputs_ref).clone(),
                            job_id: job.id.clone(),
                            job_name: job.name.clone(),
                            git: GitExprContext {
                                branch: String::new(),
                                commit: String::new(),
                                worktree: initial_work_dir.display().to_string(),
                            },
                            dry_run: mode_val == CicdRunMode::DryRun,
                            job_outputs: shared_outputs_ref
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or_default(),
                            job_artifacts: shared_artifacts_ref
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or_default(),
                            ..Default::default()
                        };

                        // 无仓下游节点（如上传 / 远端部署 / WGT 发布）沿原始完整 `pipeline.jobs` 向上 BFS 继承 Git 与版本元数据，
                        // 并回写至 `job_outputs_pub` 保证 3 段式（build → upload → deploy）每跳与单节点续跑均可透传。
                        if job.repo_binding.is_none() {
                            let outputs_snap = expr_ctx.job_outputs.clone();
                            let mut visited_up = BTreeSet::new();
                            let mut queue_up = std::collections::VecDeque::new();
                            if let Some(orig_self) = all_jobs_ref.iter().find(|u| u.id == job.id) {
                                for d in &orig_self.needs {
                                    if visited_up.insert(d.job_id.clone()) {
                                        queue_up.push_back((d.job_id.clone(), job.id.clone()));
                                    }
                                }
                            }
                            while let Some((uid, consumer_id)) = queue_up.pop_front() {
                                let Some(u_job) = all_jobs_ref.iter().find(|u| u.id == uid) else {
                                    continue;
                                };
                                let same_group =
                                    job.group_key.is_some() && job.group_key == u_job.group_key;
                                let refs_from_consumer = all_jobs_ref
                                    .iter()
                                    .find(|c| c.id == consumer_id)
                                    .is_some_and(|c| job_references_upstream_job(c, &uid));
                                if !(same_group || refs_from_consumer) {
                                    continue;
                                }
                                if let Some(u_out) = outputs_snap.get(&uid) {
                                    if rec.branch.is_empty()
                                        && let Some(v) = u_out.get("git_branch")
                                    {
                                        rec.branch = v.clone();
                                        expr_ctx.git.branch = v.clone();
                                        job_outputs_pub.insert("git_branch".into(), v.clone());
                                    }
                                    if rec.commit_oid.is_empty()
                                        && let Some(v) = u_out.get("git_commit")
                                    {
                                        rec.commit_oid = v.clone();
                                        expr_ctx.git.commit = v.clone();
                                        job_outputs_pub.insert("git_commit".into(), v.clone());
                                    }
                                    if rec.repo_rel.is_empty()
                                        && let Some(v) = u_out.get("repo_rel")
                                    {
                                        rec.repo_rel = v.clone();
                                        job_outputs_pub.insert("repo_rel".into(), v.clone());
                                    }
                                    if rec.base_dev_oid.is_none()
                                        && let Some(v) = u_out.get("git_base_dev_oid")
                                    {
                                        rec.base_dev_oid = Some(v.clone());
                                        job_outputs_pub
                                            .insert("git_base_dev_oid".into(), v.clone());
                                    }
                                    if rec.release_branch.is_none()
                                        && let Some(v) = u_out.get("git_release_branch")
                                    {
                                        rec.release_branch = Some(v.clone());
                                        job_outputs_pub
                                            .insert("git_release_branch".into(), v.clone());
                                    }
                                    if expr_ctx.version_name.is_none()
                                        && let Some(v) = u_out.get("version_name")
                                    {
                                        expr_ctx.version_name = Some(v.clone());
                                        job_outputs_pub.insert("version_name".into(), v.clone());
                                    }
                                    if expr_ctx.version_code.is_none()
                                        && let Some(v) = u_out.get("version_code")
                                    {
                                        expr_ctx.version_code = Some(v.clone());
                                        job_outputs_pub.insert("version_code".into(), v.clone());
                                    }
                                }
                                for d in &u_job.needs {
                                    if visited_up.insert(d.job_id.clone()) {
                                        queue_up.push_back((d.job_id.clone(), uid.clone()));
                                    }
                                }
                            }
                        }

                        let job_gen_files: &[String] = job
                            .repo_binding
                            .as_ref()
                            .and_then(|b| ctx_ref.generated_files_by_repo.get(&b.repo_rel))
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let mut step_ctx = StepExecCtx {
                            run_id: run_id_ref,
                            mode: mode_val,
                            env: env_ref,
                            runner: &ctx_ref.runner,
                            ssh_creds_by_conn: ssh_creds_map_ref,
                            default_ssh_creds: default_ssh_creds_ref,
                            extra_tool_bins: extra_bins_ref,
                            cd_tools: &ctx_ref.cd_tools,
                            tmp_root: &ctx_ref.tmp_root,
                            job_artifact_dir: &job_art_dir,
                            cache_root: &ctx_ref.cache_root,
                            manual_protected: ctx_ref.manual_protected,
                            approval_granted: ctx_ref.approval_granted,
                            allow_ci_git_push: ctx_ref.allow_ci_git_push,
                            job: &job,
                            source_binding: source_binding.as_ref(),
                            generated_files: job_gen_files,
                            work_dir: initial_work_dir,
                            job_log_path: Some(job_log_path.clone()),
                            recovery:ctx_ref.prior_run.as_ref().and_then(|p|p.jobs.iter().find(|r|r.id==job.id)).and_then(|r|recoverable_delivery(&job,r)),
                            step_log_path: None,
                            expr_ctx: &mut expr_ctx,
                            scrubber: scrubber_ref,
                            secret_bag: secret_bag_ref,
                            staging_guards: staging_guards_ref,
                            live_staged_paths: live_staged_ref,
                            upload_sem: upload_sem_ref,
                            cancel: cancel_ref,
                            fail_abort: fail_fast.then_some(fail_abort_ref),
                            on_log: &|line| emit_log(line),
                        };

                        // 节点级 condition 判断
                        let cond_ok = match job.condition.as_deref() {
                            Some(cond) if !cond.trim().is_empty() => {
                                eval_condition(cond, step_ctx.expr_ctx)
                            }
                            _ => Ok(true),
                        };

                        let mut cleanup_worktree: Option<(PathBuf, PathBuf)> = None;
                        let mut cleanup_branch: Option<(PathBuf, String)> = None;
                        let mut pre_build_dirty_gen: Option<BTreeSet<String>> = None;
                        let track_gen_for_job = !job_gen_files.is_empty()
                            && !matches!(mode_val, CicdRunMode::DryRun | CicdRunMode::DeployOnly);
                        job_failed = false;
                        job_cancelled = false;
                        job_error = None;
                        let mut attempt_permission_denied = false;
                        let mut ran_any_step = false;
                        let mut skipped_by_mode = 0usize;
                        let checkout_lock_path: Option<PathBuf> = source_binding
                            .as_ref()
                            .and_then(|s| match &s.source {
                                crate::cicd::CicdSource::CurrentCheckout { path, .. } => {
                                    Some(path.clone())
                                }
                                _ => None,
                            });
                        let checkout_mutex: Option<Arc<Mutex<()>>> =
                            checkout_lock_path.and_then(|p| {
                                let mut map = workdir_mutexes_ref.lock().ok()?;
                                Some(Arc::clone(
                                    map.entry(p).or_insert_with(|| Arc::new(Mutex::new(()))),
                                ))
                            });
                        let mut workdir_guard = None;

                        match cond_ok {
                            Ok(false) => {
                                rec.status = JobStatus::Skipped;
                                rec.error = Some("节点条件未满足，已跳过".into());
                            }
                            Err(e) => {
                                job_failed = true;
                                job_error = Some(format!("节点条件解析失败 · {e}"));
                            }
                            Ok(true) => {
                                for (sidx, step) in job.steps.iter().enumerate() {
                                    if !step.enabled {
                                        // 禁用 VersionBump 时仍只读注入当前版本号供打包/校验/通知与下游节点使用。
                                        if let StepKind::VersionBump(ref vb) = step.kind {
                                            probe_disabled_version_bump(&mut step_ctx, step, vb);
                                            if let Some(ref vn) = step_ctx.expr_ctx.version_name {
                                                job_outputs_pub
                                                    .insert("version_name".into(), vn.clone());
                                            }
                                            if let Some(ref vc) = step_ctx.expr_ctx.version_code {
                                                job_outputs_pub
                                                    .insert("version_code".into(), vc.clone());
                                            }
                                        }
                                        continue;
                                    }
                                    if !step_runs_in_mode(step, mode_val) {
                                        skipped_by_mode += 1;
                                        if let Some(sr) = rec.steps.get_mut(sidx) {
                                            sr.status = StepStatus::Skipped;
                                            on_event(CicdRunEventV2::Step {
                                                job_id: job.id.clone(),
                                                step: Box::new(sr.clone()),
                                            });
                                        }
                                        continue;
                                    }
                                    if cancel_ref.load(Ordering::Acquire)
                                        || (fail_fast && fail_abort_ref.load(Ordering::Acquire))
                                    {
                                        let is_c = cancel_ref.load(Ordering::Acquire);
                                        if is_c {
                                            job_cancelled = true;
                                        } else {
                                            job_failed = true;
                                            job_error = Some("因其他节点失败已中止".into());
                                        }
                                        if let Some(sr) = rec.steps.get_mut(sidx) {
                                            sr.status = if is_c {
                                                StepStatus::Cancelled
                                            } else {
                                                StepStatus::Skipped
                                            };
                                            on_event(CicdRunEventV2::Step {
                                                job_id: job.id.clone(),
                                                step: Box::new(sr.clone()),
                                            });
                                        }
                                        break;
                                    }
                                    if let Some(ref sc) = step.condition
                                        && !sc.trim().is_empty()
                                    {
                                        match eval_condition(sc, step_ctx.expr_ctx) {
                                            Ok(false) => {
                                                if let Some(sr) = rec.steps.get_mut(sidx) {
                                                    sr.status = StepStatus::Skipped;
                                                    on_event(CicdRunEventV2::Step {
                                                        job_id: job.id.clone(),
                                                        step: Box::new(sr.clone()),
                                                    });
                                                }
                                                continue;
                                            }
                                            Err(e) => {
                                                let err_msg = format!("步骤条件解析失败 · {e}");
                                                if let Some(sr) = rec.steps.get_mut(sidx) {
                                                    sr.status = StepStatus::Failed;
                                                    sr.error = Some(err_msg.clone());
                                                    on_event(CicdRunEventV2::Step {
                                                        job_id: job.id.clone(),
                                                        step: Box::new(sr.clone()),
                                                    });
                                                }
                                                job_failed = true;
                                                job_error = Some(err_msg);
                                                rec.failed_step_id = Some(step.id.clone());
                                                break;
                                            }
                                            Ok(true) => {}
                                        }
                                    }

                                    // 仅在主检出本地阶段持有 workdir 锁；进入 Deploy 阶段立即释放以避免阻塞同仓并行。
                                    let eff_phase = step.kind.effective_phase(step.phase);
                                    if eff_phase == StepPhase::Deploy {
                                        workdir_guard = None;
                                    } else if workdir_guard.is_none()
                                        && let Some(ref m) = checkout_mutex
                                    {
                                        workdir_guard = m.lock().ok();
                                    }

                                    // 先获取对应资源池配额再启动步骤超时看门狗，避免排队误判超时。
                                    let pool_sem = match step.kind.concurrency_pool() {
                                        StepConcurrencyPool::None => None,
                                        StepConcurrencyPool::Build => Some(build_sem_ref),
                                        StepConcurrencyPool::Upload => Some(upload_sem_ref),
                                        StepConcurrencyPool::Deploy => Some(deploy_sem_ref),
                                    };
                                    let _pool_permit = if let Some(sem) = pool_sem {
                                        let permit = sem.acquire(
                                            cancel_ref.as_ref(),
                                            fail_fast.then_some(fail_abort_ref.as_ref()),
                                        );
                                        if permit.is_none() {
                                            let is_c = cancel_ref.load(Ordering::Acquire);
                                            if is_c {
                                                job_cancelled = true;
                                            } else {
                                                job_failed = true;
                                                job_error = Some("因其他节点失败已中止".into());
                                            }
                                            if let Some(sr) = rec.steps.get_mut(sidx) {
                                                sr.status = if is_c {
                                                    StepStatus::Cancelled
                                                } else {
                                                    StepStatus::Skipped
                                                };
                                                on_event(CicdRunEventV2::Step {
                                                    job_id: job.id.clone(),
                                                    step: Box::new(sr.clone()),
                                                });
                                            }
                                            break;
                                        }
                                        permit
                                    } else {
                                        None
                                    };
                                    ran_any_step = true;

                                    // 计算节点剩余时间与步骤超时的较严者。
                                    let job_rem = job_deadline
                                        .map(|d| d.saturating_duration_since(Instant::now()));
                                    if job_deadline.is_some() && job_rem == Some(Duration::ZERO) {
                                        let to_secs = job.timeout_secs.unwrap_or(0);
                                        let err_msg =
                                            format!("节点「{}」执行超时（{to_secs}s）", job.name);
                                        step_ctx.emit(format!("[步骤失败] {err_msg}"));
                                        if let Some(sr) = rec.steps.get_mut(sidx) {
                                            sr.status = StepStatus::Failed;
                                            sr.error = Some(err_msg.clone());
                                            on_event(CicdRunEventV2::Step {
                                                job_id: job.id.clone(),
                                                step: Box::new(sr.clone()),
                                            });
                                        }
                                        job_failed = true;
                                        rec.failed_step_id = Some(step.id.clone());
                                        job_error = Some(err_msg);
                                        break;
                                    }
                                    let step_dur = step
                                        .timeout_secs
                                        .filter(|&s| s > 0)
                                        .map(Duration::from_secs);
                                    let (eff_timeout, timeout_msg) = match (job_rem, step_dur) {
                                        (Some(jr), Some(sd)) => {
                                            if sd <= jr {
                                                (
                                                    Some(sd),
                                                    format!(
                                                        "步骤「{}」执行超时（{}s）",
                                                        step.name,
                                                        step.timeout_secs.unwrap_or(0)
                                                    ),
                                                )
                                            } else {
                                                (
                                                    Some(jr),
                                                    format!(
                                                        "节点「{}」执行超时（{}s）",
                                                        job.name,
                                                        job.timeout_secs.unwrap_or(0)
                                                    ),
                                                )
                                            }
                                        }
                                        (None, Some(sd)) => (
                                            Some(sd),
                                            format!(
                                                "步骤「{}」执行超时（{}s）",
                                                step.name,
                                                step.timeout_secs.unwrap_or(0)
                                            ),
                                        ),
                                        (Some(jr), None) => (
                                            Some(jr),
                                            format!(
                                                "节点「{}」执行超时（{}s）",
                                                job.name,
                                                job.timeout_secs.unwrap_or(0)
                                            ),
                                        ),
                                        (None, None) => (None, String::new()),
                                    };

                                    let step_log = steps_log_dir_ref.join(format!(
                                        "{}__{}.log",
                                        safe_name(&job.id),
                                        safe_name(&step.id)
                                    ));
                                    step_ctx.step_log_path = Some(step_log.clone());
                                    if let Some(sr) = rec.steps.get_mut(sidx) {
                                        sr.status = StepStatus::Running;
                                        sr.log_path = Some(step_log.display().to_string());
                                        on_event(CicdRunEventV2::Step {
                                            job_id: job.id.clone(),
                                            step: Box::new(sr.clone()),
                                        });
                                    }
                                    let st_started = Instant::now();
                                    step_ctx.emit(format!(
                                        "── 步骤 {}/{}: {} ({}) ──",
                                        sidx + 1,
                                        job.steps.len(),
                                        step.name,
                                        step.kind.label()
                                    ));
                                    let watchdog = TimeoutCancelGuard::spawn(
                                        cancel_ref,
                                        fail_fast.then_some(fail_abort_ref),
                                        eff_timeout,
                                    );
                                    // 若节点未执行 GitCheckout 步骤即进入构建步骤，在首步前采集洁净快照。
                                    if track_gen_for_job
                                        && pre_build_dirty_gen.is_none()
                                        && !matches!(step.kind, StepKind::GitCheckout(_))
                                        && cleanup_worktree.is_none()
                                        && step_ctx.work_dir.join(".git").exists()
                                    {
                                        pre_build_dirty_gen = Some(
                                            crate::cicd::snapshot_dirty_generated_paths(
                                                &step_ctx.work_dir,
                                                job_gen_files,
                                            ),
                                        );
                                    }
                                    let exec_res = {
                                        let mut per_step_ctx = StepExecCtx {
                                            run_id: step_ctx.run_id,
                                            recovery:step_ctx.recovery,
                                            mode: step_ctx.mode,
                                            env: step_ctx.env,
                                            runner: step_ctx.runner,
                                            ssh_creds_by_conn: step_ctx.ssh_creds_by_conn,
                                            default_ssh_creds: step_ctx.default_ssh_creds,
                                            extra_tool_bins: step_ctx.extra_tool_bins,
                                            cd_tools: step_ctx.cd_tools,
                                            tmp_root: step_ctx.tmp_root,
                                            job_artifact_dir: step_ctx.job_artifact_dir,
                                            cache_root: step_ctx.cache_root,
                                            manual_protected: step_ctx.manual_protected,
                                            approval_granted: step_ctx.approval_granted,
                                            allow_ci_git_push: step_ctx.allow_ci_git_push,
                                            job: step_ctx.job,
                                            source_binding: step_ctx.source_binding,
                                            generated_files: step_ctx.generated_files,
                                            work_dir: step_ctx.work_dir.clone(),
                                            job_log_path: step_ctx.job_log_path.clone(),
                                            step_log_path: step_ctx.step_log_path.clone(),
                                            expr_ctx: step_ctx.expr_ctx,
                                            scrubber: step_ctx.scrubber,
                                            secret_bag: step_ctx.secret_bag,
                                            staging_guards: step_ctx.staging_guards,
                                            live_staged_paths: step_ctx.live_staged_paths,
                                            upload_sem: step_ctx.upload_sem,
                                            cancel: &watchdog.child_cancel,
                                            fail_abort: step_ctx.fail_abort,
                                            on_log: step_ctx.on_log,
                                        };
                                        let res = execute_step(&mut per_step_ctx, step);
                                        step_ctx.work_dir = per_step_ctx.work_dir;
                                        res
                                    };
                                    let timed_out = watchdog.is_timed_out();
                                    drop(watchdog);
                                    // 在错误分支之前接收回执与 HTTP 结构化结果，非零/业务校验失败/失联和策略阻断均需保留独立证据。
                                    let exec_res = exec_res.and_then(|mut out| {
                                        if let Some(h) = out.http.take()
                                            && let Some(sr) = rec.steps.get_mut(sidx)
                                        {
                                            sr.http = Some(h);
                                        }
                                        if let Some((kind, msg)) = out.step_error.take() {
                                            return Err(io::Error::new(kind, msg));
                                        }
                                        if let Some(r) = out.delivery.take() {
                                            let allowed = r.allows_downstream();
                                            let msg = format!(
                                                "{} · {}",
                                                r.label(),
                                                r.error.as_deref().unwrap_or("请核验清理与恢复条件")
                                            );
                                            let kind = if r.cancelled {
                                                io::ErrorKind::Interrupted
                                            } else {
                                                io::ErrorKind::Other
                                            };
                                            if let Some(sr) = rec.steps.get_mut(sidx) {
                                                sr.exit_code = r.main_code;
                                                sr.delivery = Some(r);
                                            }
                                            if !allowed {
                                                return Err(io::Error::new(kind, msg));
                                            }
                                        }
                                        Ok(out)
                                    });
                                    match exec_res {
                                        Ok(outcome) => {
                                            let elapsed = st_started.elapsed().as_millis() as u64;
                                            if let Some(cu) = outcome.checkout_update {
                                                rec.branch = cu.branch.clone();
                                                rec.commit_oid = cu.commit_oid.clone();
                                                rec.dirty = cu.dirty;
                                                rec.base_dev_oid = cu.base_dev_oid.clone();
                                                rec.release_branch = cu.release_branch.clone();
                                                rec.included_commits = cu.included_commits;
                                                rec.dropped_commits = cu.dropped_commits;
                                                if !cu.branch.is_empty() {
                                                    job_outputs_pub
                                                        .insert("git_branch".into(), cu.branch);
                                                }
                                                if !cu.commit_oid.is_empty() {
                                                    job_outputs_pub
                                                        .insert("git_commit".into(), cu.commit_oid);
                                                }
                                                if !rec.repo_rel.is_empty() {
                                                    job_outputs_pub.insert(
                                                        "repo_rel".into(),
                                                        rec.repo_rel.clone(),
                                                    );
                                                }
                                                if let Some(ref bdo) = cu.base_dev_oid {
                                                    job_outputs_pub.insert(
                                                        "git_base_dev_oid".into(),
                                                        bdo.clone(),
                                                    );
                                                }
                                                if let Some(ref rb) = cu.release_branch {
                                                    job_outputs_pub.insert(
                                                        "git_release_branch".into(),
                                                        rb.clone(),
                                                    );
                                                }
                                                if cu.cleanup_worktree.is_some() {
                                                    cleanup_worktree = cu.cleanup_worktree;
                                                }
                                                if cu.cleanup_branch.is_some() {
                                                    cleanup_branch = cu.cleanup_branch;
                                                }
                                            }
                                            if track_gen_for_job
                                                && matches!(step.kind, StepKind::GitCheckout(_))
                                                && cleanup_worktree.is_none()
                                            {
                                                pre_build_dirty_gen = Some(
                                                    crate::cicd::snapshot_dirty_generated_paths(
                                                        &step_ctx.work_dir,
                                                        job_gen_files,
                                                    ),
                                                );
                                            }
                                            if outcome.cache_hit {
                                                rec.cache_hit = true;
                                            }
                                            for art in outcome.artifacts {
                                                job_artifacts_map.insert(
                                                    art.name.clone(),
                                                    ArtifactExprValue {
                                                        path: art.path.clone(),
                                                        bytes: art.bytes,
                                                        size_kb: art.size_kb,
                                                        sha256: art.sha256.clone(),
                                                        md5: art.md5.clone(),
                                                    },
                                                );
                                                rec.artifacts.retain(|x| x.name != art.name);
                                                rec.artifacts.push(art);
                                            }
                                            let is_http_step =
                                                matches!(step.kind, StepKind::HttpRequest(_));
                                            if !outcome.outputs_public.is_empty() {
                                                for (k, v) in &outcome.outputs_public {
                                                    if is_http_step {
                                                        http_output_keys.insert(k.clone());
                                                    } else {
                                                        http_output_keys.remove(k);
                                                    }
                                                    job_outputs_pub.insert(k.clone(), v.clone());
                                                }
                                                step_ctx.expr_ctx.step_outputs.insert(
                                                    step.id.clone(),
                                                    outcome.outputs_public.clone(),
                                                );
                                            }
                                            if !outcome.outputs_secret.is_empty() {
                                                step_ctx
                                                    .expr_ctx
                                                    .step_secrets
                                                    .insert(step.id.clone(), outcome.outputs_secret);
                                            }
                                            if let Some(sr) = rec.steps.get_mut(sidx) {
                                                sr.status = StepStatus::Passed;
                                                sr.elapsed_ms = elapsed;
                                                // 仅对 HTTP 步骤公开输出执行正向白名单脱敏（内存原值仍供同次运行下游使用），
                                                // 非 HTTP 步骤保持原公共输出与续跑数据不变。
                                                sr.outputs_public = if is_http_step {
                                                    crate::cicd::conf::redact_http_public_outputs(
                                                        &outcome.outputs_public,
                                                        &step_ctx.current_scrubber(),
                                                    )
                                                } else {
                                                    outcome.outputs_public
                                                };
                                                sr.exit_code = outcome.exit_code;
                                                on_event(CicdRunEventV2::Step {
                                                    job_id: job.id.clone(),
                                                    step: Box::new(sr.clone()),
                                                });
                                            }
                                        }
                                        Err(e) => {
                                            let elapsed = st_started.elapsed().as_millis() as u64;
                                            let is_timeout = timed_out
                                                || e.kind() == io::ErrorKind::TimedOut;
                                            let raw_err = if is_timeout && !timeout_msg.is_empty() {
                                                timeout_msg.clone()
                                            } else {
                                                e.to_string()
                                            };
                                            let scrubbed_err =
                                                step_ctx.current_scrubber().scrub(&raw_err);
                                            step_ctx.emit(format!("[步骤失败] {scrubbed_err}"));
                                            let is_int =
                                                !is_timeout && e.kind() == io::ErrorKind::Interrupted;
                                            if e.kind() == io::ErrorKind::PermissionDenied {
                                                attempt_permission_denied = true;
                                            }
                                            if let Some(sr) = rec.steps.get_mut(sidx) {
                                                sr.status = if is_int {
                                                    StepStatus::Cancelled
                                                } else {
                                                    StepStatus::Failed
                                                };
                                                sr.elapsed_ms = elapsed;
                                                sr.error = Some(scrubbed_err.clone());
                                                on_event(CicdRunEventV2::Step {
                                                    job_id: job.id.clone(),
                                                    step: Box::new(sr.clone()),
                                                });
                                            }
                                            if !step.continue_on_error || is_int || is_timeout || replay_sensitive(&step.kind) {
                                                if is_int {
                                                    job_cancelled = true;
                                                } else {
                                                    job_failed = true;
                                                }
                                                rec.failed_step_id = Some(step.id.clone());
                                                job_error = Some(scrubbed_err);
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // 当前运行模式下无任何可执行步骤的节点（例如 BuildOnly 下的纯部署节点）标记为已跳过。
                        if !job_failed && !job_cancelled && !ran_any_step && skipped_by_mode > 0 {
                            rec.status = JobStatus::Skipped;
                            rec.error =
                                Some(format!("当前模式「{}」下无可执行步骤，已跳过", mode_val.label()));
                        }

                        drop(workdir_guard);

                        // 若本轮节点全部步骤通过，补齐声明式 `job.artifacts` 导出供下游节点引用。
                        if !job_failed
                            && !job_cancelled
                            && rec.status != JobStatus::Skipped
                            && mode_val != CicdRunMode::DryRun
                        {
                            for art_spec in &job.artifacts {
                                let name = art_spec.name.trim();
                                if name.is_empty() || job_artifacts_map.contains_key(name) {
                                    continue;
                                }
                                let Ok(expanded) = step_ctx.eval_str(&art_spec.path) else {
                                    continue;
                                };
                                let resolved = if Path::new(&expanded).is_absolute()
                                    && Path::new(&expanded).is_file()
                                {
                                    Ok(PathBuf::from(&expanded))
                                } else {
                                    resolve_artifact(&step_ctx.work_dir, &expanded)
                                };
                                if let Ok(path) = resolved
                                    && path.is_file()
                                    && let Ok(meta) = fs::metadata(&path)
                                {
                                    let bytes = meta.len();
                                    let size_kb = bytes.div_ceil(1024);
                                    let sha256 = file_sha256(&path).ok();
                                    let path_str = path.display().to_string();
                                    job_artifacts_map.insert(
                                        name.to_owned(),
                                        ArtifactExprValue {
                                            path: path_str.clone(),
                                            bytes,
                                            size_kb,
                                            sha256: sha256.clone(),
                                            md5: None,
                                        },
                                    );
                                    rec.artifacts.retain(|x| x.name != name);
                                    rec.artifacts.push(ArtifactRecord {
                                        name: name.to_owned(),
                                        path: path_str,
                                        bytes,
                                        size_kb,
                                        sha256,
                                        md5: None,
                                    });
                                } else {
                                    step_ctx.emit(format!(
                                        "[产物提示] 声明的产物「{name}」（{expanded}）未找到，跳过导出"
                                    ));
                                }
                            }
                        }

                        // 节点结束（含产物导出后、失败或取消）时仅还原「执行前干净、执行后新变脏且命中规则」的生成文件。
                        if track_gen_for_job
                            && cleanup_worktree.is_none()
                            && let Some(ref pre_dirty) = pre_build_dirty_gen
                        {
                            let restored = crate::cicd::restore_newly_dirty_generated_paths(
                                &step_ctx.work_dir,
                                job_gen_files,
                                pre_dirty,
                            );
                            if !restored.is_empty() {
                                step_ctx.emit(format!(
                                    "[生成文件] 构建后已自动还原 {} 个文件：{}",
                                    restored.len(),
                                    restored.join(", ")
                                ));
                            }
                        }

                        // 清理本轮临时游离工作树与临时发布分支（严格先删树，仅在主仓检出该临时分支时才 detach）
                        if let Some((repo_root, wt_dir)) = cleanup_worktree {
                            let _ = gitspace_git::remove_detached_worktree(&repo_root, &wt_dir);
                        }
                        if let Some((repo_root, branch)) = cleanup_branch {
                            let _ = delete_temp_release_branch_safe(&repo_root, &branch);
                        }

                        let can_retry = job_failed && !replay_risk(&job,&rec)
                            && !job_cancelled
                            && !attempt_permission_denied
                            && !(fail_fast && fail_abort_ref.load(Ordering::Acquire))
                            && attempt < max_retries;
                        if !can_retry {
                            break;
                        }
                        emit_log(format!(
                            "[重试] 节点「{}」第 {}/{} 次重试（等待 {}s）…",
                            job.name,
                            attempt + 1,
                            max_retries,
                            backoff_secs
                        ));
                        let sleep_end = Instant::now() + Duration::from_secs(backoff_secs);
                        let mut sleep_aborted = false;
                        while Instant::now() < sleep_end {
                            if cancel_ref.load(Ordering::Acquire) {
                                job_cancelled = true;
                                job_failed = false;
                                job_error = Some("重试等待期间已中止".into());
                                sleep_aborted = true;
                                break;
                            }
                            if fail_fast && fail_abort_ref.load(Ordering::Acquire) {
                                sleep_aborted = true;
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        if sleep_aborted {
                            break;
                        }
                    }

                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                    if http_output_keys.is_empty() {
                        rec.outputs_public = job_outputs_pub.clone();
                    } else {
                        let rec_scrubber = scrubber_ref
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        let http_only: BTreeMap<String, String> = job_outputs_pub
                            .iter()
                            .filter(|(k, _)| http_output_keys.contains(*k))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        let redacted_http =
                            crate::cicd::conf::redact_http_public_outputs(&http_only, &rec_scrubber);
                        rec.outputs_public = job_outputs_pub
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.clone(),
                                    redacted_http
                                        .get(k)
                                        .cloned()
                                        .unwrap_or_else(|| v.clone()),
                                )
                            })
                            .collect();
                    }

                    let final_status =
                        if rec.status == JobStatus::Skipped && !job_failed && !job_cancelled {
                            JobStatus::Skipped
                        } else if job_cancelled {
                            any_cancelled_ref.store(true, Ordering::SeqCst);
                            JobStatus::Cancelled
                        } else if job_failed {
                            if !job.continue_on_error || replay_risk(&job,&rec) {
                                any_failed_ref.store(true, Ordering::SeqCst);
                                if fail_fast {
                                    fail_abort_ref.store(true, Ordering::SeqCst);
                                }
                                if let Ok(mut first) = first_failed_ref.lock()
                                    && first.is_none()
                                {
                                    *first = Some(job.name.clone());
                                }
                            }
                            JobStatus::Failed
                        } else {
                            if !job_outputs_pub.is_empty()
                                && let Ok(mut g) = shared_outputs_ref.lock()
                            {
                                g.insert(job.id.clone(), job_outputs_pub);
                            }
                            if !job_artifacts_map.is_empty()
                                && let Ok(mut g) = shared_artifacts_ref.lock()
                            {
                                g.insert(job.id.clone(), job_artifacts_map);
                            }
                            // 仅在真正完成部署（或仅构建模式 / 同组件无下游部署节点）时写入 DeployMetaLine，
                            // 避免 3 段式里 build/upload 通过但 deploy 失败时误记为已上线。
                            let has_real_deploy = job.steps.iter().any(|s| {
                                s.enabled
                                    && matches!(
                                        s.kind,
                                        StepKind::SshExec(_)
                                            | StepKind::LocalScript(_)
                                            | StepKind::HttpRequest(_)
                                    )
                            });
                            let has_downstream_deploy =
                                job.group_key.as_ref().is_some_and(|gk| {
                                    all_jobs_ref.iter().any(|other| {
                                        other.id != job.id
                                            && other.group_key.as_ref() == Some(gk)
                                            && other.steps.iter().any(|s| {
                                                s.enabled
                                                    && matches!(
                                                        s.kind,
                                                        StepKind::SshExec(_)
                                                            | StepKind::LocalScript(_)
                                                            | StepKind::HttpRequest(_)
                                                    )
                                            })
                                    })
                                });
                            let should_write_meta = mode_val == CicdRunMode::BuildOnly
                                || has_real_deploy
                                || !has_downstream_deploy;
                            if should_write_meta
                                && !rec.commit_oid.is_empty()
                                && mode_val != CicdRunMode::DryRun
                            {
                                let meta = DeployMetaLine {
                                    env: env_ref.id.clone(),
                                    mode: mode_val.key().into(),
                                    target: job
                                        .group_key
                                        .clone()
                                        .unwrap_or_else(|| rec.id.clone()),
                                    repo: rec.repo_rel.clone(),
                                    branch: rec.branch.clone(),
                                    commit: rec.commit_oid.clone(),
                                    base_oid: rec.base_dev_oid.clone(),
                                    release_branch: rec.release_branch.clone(),
                                    included: rec.included_commits.clone(),
                                    dropped: rec.dropped_commits.clone(),
                                    passed: true,
                                };
                                if let Ok(json) = serde_json::to_string(&meta) {
                                    append_line(
                                        run_log_path_ref,
                                        &format!("{DEPLOY_META_PREFIX}{json}"),
                                    );
                                }
                            }
                            JobStatus::Passed
                        };
                    rec.status = final_status;
                    if rec.error.is_none() {
                        rec.error = job_error;
                    }
                    emit_job(job_idx, &rec);

                    if let Ok(mut st) = state_lock_ref.lock() {
                        st.statuses[job_idx] = final_status;
                        st.completed += 1;
                        state_cv_ref.notify_all();
                    }
                });
            }
        }
    });

    let all_ok = !any_failed.load(Ordering::Acquire);
    let cancelled = any_cancelled.load(Ordering::Acquire);
    if let Ok(guards) = staging_guards.lock() {
        for g in guards.values() {
            if all_ok && !cancelled {
                g.mark_succeeded();
            }
            if !all_ok || cancelled || !g.keep_on_success() {
                g.cleanup_with_log(&emit_log);
            }
        }
    }
    let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
    let passed = all_ok && !cancelled;
    emit_log(format!(
        "=== 流水线结束 · {} ===",
        if passed {
            "全部通过"
        } else if cancelled {
            "已中止"
        } else {
            "存在失败节点"
        }
    ));
    super::steps::flush_log_dir(&run_log_dir);
    finish(passed, cancelled)
}
