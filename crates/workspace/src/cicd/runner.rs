//! CI/CD 本地构建、拓扑波次调度、并发上传与串行远端部署编排执行器。

use super::{
    CicdEvent, CicdResources, CicdRunContext, CicdRunMode, CicdRunRecord, CicdSource,
    CicdTargetConfig, CicdTargetRequest, CicdToolchainConfig, CombinedCancelGuard, DeployEnv,
    DirLockGuard, DirtyBranchPolicy, EnvServerCredentials, PreparedTarget, ReleaseCheckoutStrategy,
    RemoteStagingGuard, SecretScrubber, TargetRunRecord, TargetStage, TempWorktreeGuard,
    archive::{resolve_artifact, verify_and_prepare_artifact},
    cache::{compute_build_cache_key, restore_cached_artifact, store_cached_artifact},
    cd::{
        self, CdToolOverrides, UploadItem, deploy_remote_target_with_tail, describe_remote_failure,
        preflight_remote_server, wait_for_http_health,
    },
    cleanup_prepared,
    conf::{
        check_conf_0600, load_env_from_conf, normalize_conf_prefix, read_conf_tool_bins,
        validate_server_ssh_config,
    },
    config::{default_five, default_thirty},
    ensure_safe_reusable_dir, expand_deploy_args, format_bytes, is_aborted,
    logs::{DeployMetaLine, RunLogWriter, prune_old_entries},
    now_stamp, pipeline,
    process::{
        SourcePrepOutput, resolve_js_preflight_commands, run_streaming_cmd, to_git_checkout_mode,
    },
};
use gitspace_git::cicd::{
    ReleaseBranchOutcome, add_detached_worktree_at_oid, assemble_selective_release_branch,
    inspect_primary_pull_target, list_recent_commits, resolve_commit_oid, sync_reusable_deploy_dir,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// 兼容旧调用签名的五段式本地 CI/CD 执行入口。
#[allow(clippy::too_many_arguments)]
pub fn execute_cicd_run(
    lock_path: PathBuf,
    tmp_root: PathBuf,
    env: DeployEnv,
    mode: CicdRunMode,
    resources: CicdResources,
    requests: Vec<CicdTargetRequest>,
    manual_protected: bool,
    cancel: Arc<AtomicBool>,
    on_event: &(dyn Fn(CicdEvent) + Send + Sync),
) -> CicdRunRecord {
    let base_parent = lock_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| tmp_root.clone());
    let ctx = CicdRunContext {
        lock_path,
        tmp_root,
        log_root: base_parent.join("cicd-logs"),
        artifact_root: base_parent.join("cicd-artifacts"),
        cache_root: base_parent.join("cicd-cache"),
        keep_logs: default_thirty(),
        keep_runs: default_five(),
        manual_protected,
        cd_tools: CdToolOverrides::default(),
        toolchain: CicdToolchainConfig::default(),
        pull_before_primary_build: false,
        fail_fast: true,
        dirty_branch_policy: DirtyBranchPolicy::default(),
        enforce_backend_before_frontend: true,
        generated_files_by_repo: BTreeMap::new(),
    };
    execute_cicd_run_with_context(ctx, env, mode, resources, requests, cancel, on_event)
}

/// 执行带真并发构建池、分目标日志、轮转与内容指纹缓存的五段式本地 CI/CD 流水线（应在后台线程调用）。
pub fn execute_cicd_run_with_context(
    ctx: CicdRunContext,
    env: DeployEnv,
    mode: CicdRunMode,
    resources: CicdResources,
    requests: Vec<CicdTargetRequest>,
    cancel: Arc<AtomicBool>,
    on_event: &(dyn Fn(CicdEvent) + Send + Sync),
) -> CicdRunRecord {
    let (run_id, started_at) = now_stamp();
    let _ = prune_old_entries(&ctx.log_root, ctx.keep_logs.max(1), "run-");
    let _ = prune_old_entries(&ctx.artifact_root, ctx.keep_runs.max(1), "run-");
    let run_artifact_dir = ctx.artifact_root.join(&run_id);
    let writer = RunLogWriter::create(&ctx.log_root, &run_id)
        .ok()
        .map(Arc::new);

    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let scrubber_slot: Arc<Mutex<Arc<SecretScrubber>>> =
        Arc::new(Mutex::new(Arc::new(SecretScrubber::default())));
    let emit_log = |line: String| {
        let scrubbed = scrubber_slot.lock().map(|s| s.scrub(&line)).unwrap_or(line);
        if let Some(ref w) = writer {
            w.append_run(&scrubbed);
        }
        if let Ok(mut buf) = logs.lock() {
            if buf.len() >= 1000 {
                let drop_n = buf.len() - 999;
                buf.drain(..drop_n);
            }
            buf.push(scrubbed.clone());
        }
        on_event(CicdEvent::Log(scrubbed));
    };

    let records = Arc::new(Mutex::new(
        requests
            .iter()
            .map(|r| TargetRunRecord {
                id: r.config.id.clone(),
                repo_rel: r.config.repo_rel.clone(),
                label: r.config.label.clone(),
                source_label: r.source.label(),
                stage: TargetStage::Pending,
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    ));

    let emit_target = |idx: usize, rec: &TargetRunRecord| {
        if let Ok(mut list) = records.lock()
            && let Some(slot) = list.get_mut(idx)
        {
            *slot = rec.clone();
        }
        on_event(CicdEvent::Target(Box::new(rec.clone())));
    };

    let emit_failure_summary = || {
        let failed: Vec<(String, String)> = records
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|r| r.stage == TargetStage::Failed)
                    .map(|r| {
                        (
                            r.label.clone(),
                            r.error
                                .clone()
                                .unwrap_or_else(|| "未知错误（请查看目标日志）".into()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !failed.is_empty() {
            emit_log("=== 失败诊断汇总 ===".into());
            for (label, err) in failed {
                emit_log(format!("[{label}] {err}"));
            }
        }
    };

    let finish = |passed: bool, cancelled: bool| -> CicdRunRecord {
        // 终态硬不变量：任何已完成记录不得残留进行中/未决阶段的目标。
        let mut converged: Vec<TargetRunRecord> = Vec::new();
        if let Ok(mut list) = records.lock() {
            for rec in list.iter_mut() {
                if matches!(
                    rec.stage,
                    TargetStage::Pending
                        | TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Verifying
                        | TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Deploying
                ) {
                    rec.stage = if cancelled {
                        TargetStage::Cancelled
                    } else if passed {
                        TargetStage::Passed
                    } else {
                        TargetStage::Skipped
                    };
                    if rec.error.is_none() && !passed {
                        rec.error = Some(if cancelled {
                            "用户中止，已结束该目标".into()
                        } else {
                            "因前序目标失败已跳过（运行已结束）".into()
                        });
                    }
                    converged.push(rec.clone());
                }
            }
        }
        for rec in converged {
            on_event(CicdEvent::Target(Box::new(rec)));
        }
        if !passed && !cancelled {
            emit_failure_summary();
        }
        let final_records = records.lock().map(|v| v.clone()).unwrap_or_default();
        let log_tail = logs.lock().map(|v| v.clone()).unwrap_or_default();
        let record = CicdRunRecord {
            run_id: run_id.clone(),
            started_at: started_at.clone(),
            env_id: env.id.clone(),
            env_name: env.name.clone(),
            mode,
            passed,
            cancelled,
            targets: final_records,
            log_tail,
            log_dir: writer.as_ref().map(|w| w.run_dir.display().to_string()),
            run_log_path: writer
                .as_ref()
                .map(|w| w.run_log_path.display().to_string()),
            artifact_dir: Some(run_artifact_dir.display().to_string()),
        };
        if let Some(ref w) = writer {
            w.write_manifest(&record);
        }
        record
    };

    emit_log(format!(
        "=== 开始 {} · 环境「{}」· 目标 {} 个 · 并发 {} ===",
        mode.label(),
        env.name,
        requests.len(),
        resources.build_jobs.clamp(1, 8)
    ));

    if matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly) && ctx.manual_protected
    {
        let msg = "当前处于人工验收保护期，已拦截真实发布（仍可使用预演或仅构建）".to_owned();
        emit_log(format!("[拦截] {msg}"));
        for idx in 0..requests.len() {
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            rec.stage = TargetStage::Skipped;
            rec.error = Some(msg.clone());
            emit_target(idx, &rec);
        }
        return finish(false, false);
    }

    let _lock = if mode != CicdRunMode::DryRun {
        match DirLockGuard::acquire(ctx.lock_path.clone()) {
            Ok(g) => Some(g),
            Err(e) => {
                let msg = e.to_string();
                emit_log(format!("[错误] {msg}"));
                for idx in 0..requests.len() {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Preflight);
                    rec.error = Some(msg.clone());
                    emit_target(idx, &rec);
                }
                return finish(false, false);
            }
        }
    } else {
        None
    };

    if let Some(cfg_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty())
        && env.require_0600
        && let Err(e) = check_conf_0600(Path::new(cfg_path))
    {
        let msg = e.to_string();
        emit_log(format!("[预检失败] {msg}"));
        for idx in 0..requests.len() {
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            rec.stage = TargetStage::Failed;
            rec.failed_stage = Some(TargetStage::Preflight);
            rec.error = Some(msg.clone());
            emit_target(idx, &rec);
        }
        return finish(false, false);
    }

    // 加载外部 `.conf` 中的内存凭据并激活全局日志脱敏（密码绝不落盘或进日志）。
    let extra_tool_bins: Vec<PathBuf> = env
        .config_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|p| read_conf_tool_bins(Path::new(p)))
        .unwrap_or_default();
    let mut env_creds = EnvServerCredentials::default();
    if let Some(ref server) = env.server {
        if let Some(cfg_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty()) {
            let prefix = normalize_conf_prefix(&server.conf_prefix, &env.id);
            match load_env_from_conf(Path::new(cfg_path), &prefix, env.require_0600) {
                Ok((_, loaded)) => {
                    env_creds = loaded;
                }
                Err(e) if mode != CicdRunMode::DryRun => {
                    let msg = format!("读取外部凭据配置失败 · {e}");
                    emit_log(format!("[预检失败] {msg}"));
                    for idx in 0..requests.len() {
                        let mut rec = records
                            .lock()
                            .ok()
                            .and_then(|l| l.get(idx).cloned())
                            .unwrap_or_default();
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Preflight);
                        rec.error = Some(msg.clone());
                        emit_target(idx, &rec);
                    }
                    return finish(false, false);
                }
                Err(_) => {}
            }
        }
        let scrubber = Arc::new(SecretScrubber::from_credentials(&env_creds));
        if let Ok(mut slot) = scrubber_slot.lock() {
            *slot = Arc::clone(&scrubber);
        }

        let has_native_cd_target = requests
            .iter()
            .any(|r| r.config.deploy_cmd_override.is_empty());
        if has_native_cd_target {
            if mode == CicdRunMode::DryRun {
                if let Err(e) = validate_server_ssh_config(server) {
                    let msg = format!("服务器 SSH 配置校验失败 · {e}");
                    emit_log(format!("[预检失败] {msg}"));
                    for idx in 0..requests.len() {
                        let mut rec = records
                            .lock()
                            .ok()
                            .and_then(|l| l.get(idx).cloned())
                            .unwrap_or_default();
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Preflight);
                        rec.error = Some(msg.clone());
                        emit_target(idx, &rec);
                    }
                    return finish(false, false);
                }
                for (ridx, req) in requests.iter().enumerate() {
                    if !req.config.deploy_cmd_override.is_empty() {
                        continue;
                    }
                    if let Err(e) = cd::validate_cd_target_plan(server, &env.id, &req.config) {
                        let msg = format!("CD 合约预检失败 · {e}");
                        emit_log(format!("[预检失败][{}] {msg}", req.config.repo_rel));
                        for idx in 0..requests.len() {
                            let mut rec = records
                                .lock()
                                .ok()
                                .and_then(|l| l.get(idx).cloned())
                                .unwrap_or_default();
                            if idx == ridx {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                            } else {
                                rec.stage = TargetStage::Skipped;
                                rec.error = Some(format!(
                                    "因目标「{}」CD 合约预检未通过已跳过",
                                    req.config.label
                                ));
                            }
                            emit_target(idx, &rec);
                        }
                        return finish(false, false);
                    }
                }
            } else if matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly) {
                for (ridx, req) in requests.iter().enumerate() {
                    if !req.config.deploy_cmd_override.is_empty() {
                        continue;
                    }
                    // Fail-Closed：旧版原生 SSH/SCP 路径无法发布附属产物（如 WGT 更新包），预检阶段直接拦截。
                    if req.include_extra {
                        let msg = format!(
                            "目标「{}」勾选了附属产物（{}），但旧版原生 SSH/SCP 路径不包含该产物的清洗打包与 HTTP 更新通知发布；请改用 DAG 编排中的独立 9 步 WGT 节点执行",
                            req.config.label,
                            req.config.extra_label.as_deref().unwrap_or("附属产物")
                        );
                        emit_log(format!("[预检失败][{}] {msg}", req.config.repo_rel));
                        for idx in 0..requests.len() {
                            let mut rec = records
                                .lock()
                                .ok()
                                .and_then(|l| l.get(idx).cloned())
                                .unwrap_or_default();
                            if idx == ridx {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                            } else {
                                rec.stage = TargetStage::Skipped;
                                rec.error = Some(format!(
                                    "因目标「{}」附属产物预检未通过已跳过",
                                    req.config.label
                                ));
                            }
                            emit_target(idx, &rec);
                        }
                        return finish(false, false);
                    }
                    if let Err(e) = cd::validate_cd_target_plan(server, &env.id, &req.config) {
                        let msg = format!("CD 合约预检失败 · {e}");
                        emit_log(format!("[预检失败][{}] {msg}", req.config.repo_rel));
                        for idx in 0..requests.len() {
                            let mut rec = records
                                .lock()
                                .ok()
                                .and_then(|l| l.get(idx).cloned())
                                .unwrap_or_default();
                            if idx == ridx {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                            } else {
                                rec.stage = TargetStage::Skipped;
                                rec.error = Some(format!(
                                    "因目标「{}」CD 合约预检未通过已跳过",
                                    req.config.label
                                ));
                            }
                            emit_target(idx, &rec);
                        }
                        return finish(false, false);
                    }
                }
                emit_log(format!(
                    "[远端预检] 正在校验 {}@{}:{}…",
                    server.user.trim(),
                    server.host.trim(),
                    server.port
                ));
                if let Err(e) = preflight_remote_server(
                    server,
                    &env_creds,
                    &ctx.cd_tools,
                    &scrubber,
                    &cancel,
                    &|line| emit_log(format!("[远端预检] {line}")),
                ) {
                    let msg = e.to_string();
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    emit_log(format!("[远端预检失败] {msg}"));
                    for idx in 0..requests.len() {
                        let mut rec = records
                            .lock()
                            .ok()
                            .and_then(|l| l.get(idx).cloned())
                            .unwrap_or_default();
                        rec.stage = if is_int {
                            TargetStage::Cancelled
                        } else {
                            rec.failed_stage = Some(TargetStage::Preflight);
                            TargetStage::Failed
                        };
                        rec.error = Some(msg.clone());
                        emit_target(idx, &rec);
                    }
                    return finish(false, is_int);
                }
                emit_log("[远端预检] 通过".into());
            }
        }
    }
    let active_scrubber = scrubber_slot
        .lock()
        .map(|s| Arc::clone(&s))
        .unwrap_or_else(|_| Arc::new(SecretScrubber::default()));

    // 每仓 Git 准备串行锁，避免多目标共享同一仓库时竞争 `.git/index.lock`。
    let mut repo_locks: BTreeMap<PathBuf, Arc<Mutex<()>>> = BTreeMap::new();
    for req in &requests {
        let lock_key = match &req.source {
            CicdSource::DevBranchLatest {
                checkout_strategy: ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                ..
            }
            | CicdSource::SelectiveReleaseBranch {
                checkout_strategy: ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                ..
            } => path.canonicalize().unwrap_or_else(|_| path.clone()),
            _ => req
                .repo_root
                .canonicalize()
                .unwrap_or_else(|_| req.repo_root.clone()),
        };
        repo_locks
            .entry(lock_key)
            .or_insert_with(|| Arc::new(Mutex::new(())));
    }

    // 预检编排计划：校验构建与发布依赖无环，提前输出拓扑波次摘要。
    let target_refs: Vec<&CicdTargetConfig> = requests.iter().map(|r| &r.config).collect();
    let build_plan =
        match pipeline::resolve_build_plan(&target_refs, ctx.enforce_backend_before_frontend) {
            Ok(p) => p,
            Err(msg) => {
                emit_log(format!("[编排错误] {msg}"));
                for idx in 0..requests.len() {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Preflight);
                    rec.error = Some(msg.clone());
                    emit_target(idx, &rec);
                }
                return finish(false, false);
            }
        };
    let deploy_plan =
        match pipeline::resolve_deploy_plan(&target_refs, ctx.enforce_backend_before_frontend) {
            Ok(p) => p,
            Err(msg) => {
                emit_log(format!("[编排错误] {msg}"));
                for idx in 0..requests.len() {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Preflight);
                    rec.error = Some(msg.clone());
                    emit_target(idx, &rec);
                }
                return finish(false, false);
            }
        };
    if !deploy_plan.waves.is_empty() && mode != CicdRunMode::BuildOnly {
        let wave_summary = pipeline::format_plan_waves_summary(&target_refs, &deploy_plan);
        emit_log(format!(
            "=== 发布编排计划（共 {} 波{}）：{wave_summary} ===",
            deploy_plan.waves.len(),
            if ctx.enforce_backend_before_frontend {
                " · 后端优先"
            } else {
                ""
            }
        ));
    }
    for (label, dep_id) in &deploy_plan.ignored_unselected_deps {
        emit_log(format!(
            "[编排提示] 目标「{label}」声明的发布依赖「{dep_id}」未在本次勾选集合中，已忽略该依赖边"
        ));
    }
    for (label, dep_id) in &build_plan.ignored_unselected_deps {
        emit_log(format!(
            "[编排提示] 目标「{label}」声明的构建依赖「{dep_id}」未在本次勾选集合中，已忽略该依赖边"
        ));
    }

    // 构造构建阶段 DAG 调度器（按 build_depends_on 解锁，按 build_plan 优先级出队）。
    let mut build_prio_pos = vec![0usize; requests.len()];
    for (pos, &idx) in build_plan.ordered_indices.iter().enumerate() {
        build_prio_pos[idx] = pos;
    }
    let mut build_id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, req) in requests.iter().enumerate() {
        build_id_to_idx.insert(req.config.id.as_str(), idx);
    }
    let mut build_dependents = vec![Vec::<usize>::new(); requests.len()];
    let mut build_remaining_deps = vec![0usize; requests.len()];
    for (idx, req) in requests.iter().enumerate() {
        let mut seen_dep = BTreeSet::new();
        for raw_dep in &req.config.build_depends_on {
            if let Some(&dep_idx) = build_id_to_idx.get(raw_dep.trim())
                && seen_dep.insert(dep_idx)
            {
                build_dependents[dep_idx].push(idx);
                build_remaining_deps[idx] += 1;
            }
        }
    }
    struct BuildSchedulerState {
        // 0 = 等待依赖/排队, 1 = 执行中, 2 = 成功, 3 = 失败, 4 = 中止或跳过
        status: Vec<u8>,
        prio_pos: Vec<usize>,
        dependents: Vec<Vec<usize>>,
        remaining_deps: Vec<usize>,
    }
    let sched_pair = (
        Mutex::new(BuildSchedulerState {
            status: vec![0u8; requests.len()],
            prio_pos: build_prio_pos,
            dependents: build_dependents,
            remaining_deps: build_remaining_deps,
        }),
        std::sync::Condvar::new(),
    );
    let any_failed = AtomicBool::new(false);
    let any_cancelled = AtomicBool::new(false);
    let fail_abort = Arc::new(AtomicBool::new(false));
    let first_failed_label: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mark_target_failed = |label: &str| {
        any_failed.store(true, Ordering::SeqCst);
        if let Ok(mut first) = first_failed_label.lock()
            && first.is_none()
        {
            *first = Some(label.to_owned());
        }
        if ctx.fail_fast {
            fail_abort.store(true, Ordering::SeqCst);
        }
    };
    let read_first_failed =
        || -> Option<String> { first_failed_label.lock().ok().and_then(|g| g.clone()) };
    let fail_abort_ref = ctx.fail_fast.then_some(&fail_abort);
    type PreflightGuard = Arc<Mutex<BTreeSet<Vec<String>>>>;
    let preflight_guards: Mutex<BTreeMap<PathBuf, PreflightGuard>> = Mutex::new(BTreeMap::new());
    let prepared_slot: Mutex<Vec<PreparedTarget>> = Mutex::new(Vec::new());
    let worker_count = resources.build_jobs.clamp(1, 8).min(requests.len()).max(1);

    let mark_build_done = |idx: usize, succeeded: bool, was_cancelled: bool| {
        let mut dep_skipped = Vec::new();
        if let Ok(mut st) = sched_pair.0.lock() {
            if succeeded {
                st.status[idx] = 2;
                let deps = st.dependents[idx].clone();
                for next in deps {
                    st.remaining_deps[next] = st.remaining_deps[next].saturating_sub(1);
                }
            } else {
                st.status[idx] = if was_cancelled { 4 } else { 3 };
                if !ctx.fail_fast {
                    let mut bfs = VecDeque::from(st.dependents[idx].clone());
                    while let Some(next) = bfs.pop_front() {
                        if st.status[next] == 0 {
                            st.status[next] = 4;
                            dep_skipped.push(next);
                            for downstream in st.dependents[next].clone() {
                                bfs.push_back(downstream);
                            }
                        }
                    }
                }
            }
            sched_pair.1.notify_all();
        }
        if !dep_skipped.is_empty() {
            let reason = format!(
                "因前置构建依赖「{}」未通过已跳过",
                requests[idx].config.label
            );
            for skip_idx in dep_skipped {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(skip_idx).cloned())
                    .unwrap_or_default();
                rec.stage = TargetStage::Skipped;
                rec.error = Some(reason.clone());
                emit_target(skip_idx, &rec);
                emit_log(format!("[{}] {reason}", requests[skip_idx].config.repo_rel));
            }
        }
    };

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let next_item = {
                        let Ok(mut st) = sched_pair.0.lock() else {
                            return;
                        };
                        loop {
                            let aborted = cancel.load(Ordering::Acquire)
                                || (ctx.fail_fast && fail_abort.load(Ordering::Acquire));
                            if aborted {
                                if let Some(idx) = st.status.iter().position(|&s| s == 0) {
                                    st.status[idx] = 4;
                                    sched_pair.1.notify_all();
                                    break Some((idx, true));
                                }
                                break None;
                            }
                            let ready_idx = st
                                .status
                                .iter()
                                .enumerate()
                                .filter(|(i, s)| **s == 0 && st.remaining_deps[*i] == 0)
                                .min_by_key(|(i, _)| st.prio_pos[*i])
                                .map(|(i, _)| i);
                            if let Some(idx) = ready_idx {
                                st.status[idx] = 1;
                                break Some((idx, false));
                            }
                            let has_waiting = st.status.contains(&0);
                            let has_running = st.status.contains(&1);
                            if !has_waiting || !has_running {
                                break None;
                            }
                            st = match sched_pair.1.wait(st) {
                                Ok(guard) => guard,
                                Err(_) => return,
                            };
                        }
                    };
                    let Some((idx, aborted_before_start)) = next_item else {
                        return;
                    };
                    let req = &requests[idx];
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();

                    if aborted_before_start || cancel.load(Ordering::Acquire) {
                        if cancel.load(Ordering::Acquire) {
                            any_cancelled.store(true, Ordering::SeqCst);
                            rec.stage = TargetStage::Cancelled;
                            rec.error = Some("用户中止".into());
                            emit_target(idx, &rec);
                            mark_build_done(idx, false, true);
                        } else {
                            let reason = read_first_failed()
                                .map(|name| format!("因「{name}」失败已跳过（原子构建）"))
                                .unwrap_or_else(|| "因其他目标构建失败已跳过".into());
                            rec.stage = TargetStage::Skipped;
                            rec.error = Some(reason.clone());
                            emit_target(idx, &rec);
                            emit_log(format!("[{}] {reason}", req.config.repo_rel));
                            mark_build_done(idx, false, false);
                        }
                        continue;
                    }

                    let started = Instant::now();
                    let target_log_path = writer
                        .as_ref()
                        .map(|w| w.target_log_path(&req.config.id));
                    rec.build_log_path = target_log_path
                        .as_ref()
                        .map(|p| p.display().to_string());
                    rec.stage = TargetStage::Preflight;
                    emit_target(idx, &rec);

                    let dirty_policy = req.config.effective_dirty_policy(ctx.dirty_branch_policy);
                    let lock_key = match &req.source {
                        CicdSource::DevBranchLatest {
                            checkout_strategy:
                                ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                            ..
                        }
                        | CicdSource::SelectiveReleaseBranch {
                            checkout_strategy:
                                ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                            ..
                        } => path.canonicalize().unwrap_or_else(|_| path.clone()),
                        _ => req
                            .repo_root
                            .canonicalize()
                            .unwrap_or_else(|_| req.repo_root.clone()),
                    };

                    let prep_res = (|| -> io::Result<SourcePrepOutput> {
                        let _repo_guard = repo_locks
                            .get(&lock_key)
                            .and_then(|m| m.lock().ok());
                        if is_aborted(&cancel, fail_abort_ref.map(Arc::as_ref)) {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
                        }
                        match &req.source {
                            CicdSource::CurrentCheckout { path, label } => {
                                emit_log(format!(
                                    "[{}] 预检来源 · {label} ({})",
                                    req.config.repo_rel,
                                    path.display()
                                ));
                                let is_primary =
                                    path.canonicalize().ok() == req.repo_root.canonicalize().ok();
                                let will_pull_primary = is_primary
                                    && req
                                        .config
                                        .should_pull_primary(ctx.pull_before_primary_build)
                                    && mode != CicdRunMode::DeployOnly;
                                let gen_patterns = ctx
                                    .generated_files_by_repo
                                    .get(&req.config.repo_rel)
                                    .map(Vec::as_slice)
                                    .unwrap_or(&[]);
                                let (_, _, raw_pre_dirty) = gitspace_git::head_status(path)?;
                                let mut pre_dirty = raw_pre_dirty;
                                let needs_clean_preflight = dirty_policy
                                    != DirtyBranchPolicy::KeepAndBuild
                                    || will_pull_primary;
                                let only_gen_dirty = if needs_clean_preflight
                                    && pre_dirty
                                    && !gen_patterns.is_empty()
                                {
                                    crate::cicd::generated_only_dirty_paths(path, gen_patterns)
                                        .filter(|v| !v.is_empty())
                                } else {
                                    None
                                };
                                if mode == CicdRunMode::DryRun {
                                    if let Some(ref matched) = only_gen_dirty {
                                        pre_dirty = false;
                                        emit_log(format!(
                                            "[{}] 预演：仅检测到 {} 个已配置构建生成文件变动（{}），正式执行将在拉取/构建前自动还原",
                                            req.config.repo_rel,
                                            matched.len(),
                                            matched.join(", ")
                                        ));
                                    }
                                    if pre_dirty {
                                        let hint = match dirty_policy {
                                            DirtyBranchPolicy::Fail => {
                                                "预演警告：检测到未提交变更，正式执行将直接构建失败"
                                            }
                                            DirtyBranchPolicy::DiscardAndContinue => {
                                                "预演：检测到未提交变更，正式执行将自动丢弃变更（保留 .gitignore 缓存）并继续"
                                            }
                                            DirtyBranchPolicy::KeepAndBuild => {
                                                if will_pull_primary {
                                                    "预演警告：检测到未提交变更且开启了构建前拉取，正式执行将被拦截"
                                                } else {
                                                    "预演：检测到未提交变更，正式执行将保留当前磁盘改动直接打包"
                                                }
                                            }
                                        };
                                        emit_log(format!("[{}] {hint}", req.config.repo_rel));
                                    }
                                    if will_pull_primary {
                                        let (br, rem, rem_br, is_dirty) =
                                            inspect_primary_pull_target(
                                                path,
                                                &req.config.remote_name,
                                            )?;
                                        emit_log(format!(
                                            "[{}] 预演：构建前将尝试从 {rem}/{rem_br} 快进拉取至主检出分支「{br}」{}",
                                            req.config.repo_rel,
                                            if is_dirty
                                                && dirty_policy
                                                    != DirtyBranchPolicy::DiscardAndContinue
                                            {
                                                "（警告：当前存在未提交变更，正式执行将被拦截）"
                                            } else {
                                                ""
                                            }
                                        ));
                                    }
                                } else if mode != CicdRunMode::DeployOnly {
                                    if let Some(matched) = only_gen_dirty {
                                        match gitspace_git::cicd::restore_tracked_paths(
                                            path, &matched,
                                        ) {
                                            Ok(n) => {
                                                pre_dirty = false;
                                                emit_log(format!(
                                                    "[{}] 构建前已自动还原 {n} 个构建生成文件（{}）并继续",
                                                    req.config.repo_rel,
                                                    matched.join(", ")
                                                ));
                                            }
                                            Err(e) => {
                                                emit_log(format!(
                                                    "[{}] 自动还原生成文件失败，回退原脏检查策略 · {e}",
                                                    req.config.repo_rel
                                                ));
                                            }
                                        }
                                    }
                                    if pre_dirty {
                                        match dirty_policy {
                                            DirtyBranchPolicy::Fail => {
                                                return Err(io::Error::other(
                                                    "构建分支存在未提交变更，按当前策略已直接构建失败（可先提交/储藏，或在 CI/CD 配置中切换为「丢弃并继续」）",
                                                ));
                                            }
                                            DirtyBranchPolicy::DiscardAndContinue => {
                                                if is_aborted(
                                                    &cancel,
                                                    fail_abort_ref.map(Arc::as_ref),
                                                ) {
                                                    return Err(io::Error::new(
                                                        io::ErrorKind::Interrupted,
                                                        "已中止",
                                                    ));
                                                }
                                                gitspace_git::cicd::discard_worktree_changes(path)?;
                                                emit_log(format!(
                                                    "[{}] 检测到未提交变更，按策略已丢弃工作区变更（保留 .gitignore 依赖缓存）并继续",
                                                    req.config.repo_rel
                                                ));
                                            }
                                            DirtyBranchPolicy::KeepAndBuild => {
                                                if will_pull_primary {
                                                    return Err(io::Error::other(
                                                        "主检出存在未提交变更且开启了「构建前拉取」，当前策略为「保留按磁盘构建」，无法安全快进拉取；请关闭拉取或切换为「丢弃并继续」",
                                                    ));
                                                }
                                                emit_log(format!(
                                                    "[{}] 提示：工作树存在未提交改动，按策略保留当前磁盘内容打包（不清理、不重置）",
                                                    req.config.repo_rel
                                                ));
                                            }
                                        }
                                    }
                                    if will_pull_primary {
                                        emit_log(format!(
                                            "[{}] 构建前拉取主检出远程最新代码…",
                                            req.config.repo_rel
                                        ));
                                        let guard = CombinedCancelGuard::spawn(
                                            Arc::clone(&cancel),
                                            Arc::clone(&fail_abort),
                                        );
                                        let pulled =
                                            gitspace_git::cicd::pull_primary_checkout_with_options(
                                                path,
                                                &req.config.remote_name,
                                                dirty_policy
                                                    == DirtyBranchPolicy::DiscardAndContinue,
                                                Some(guard.flag()),
                                            )?;
                                        drop(guard);
                                        let before_s =
                                            &pulled.before_oid[..pulled.before_oid.len().min(8)];
                                        let after_s =
                                            &pulled.after_oid[..pulled.after_oid.len().min(8)];
                                        if pulled.updated {
                                            emit_log(format!(
                                                "[{}] 已拉取 {}/{} → {before_s} → {after_s}",
                                                req.config.repo_rel,
                                                pulled.remote,
                                                pulled.remote_branch
                                            ));
                                        } else if pulled.ahead_count > 0 {
                                            emit_log(format!(
                                                "[{}] 主检出分支「{}」本地领先远端 {} 笔（已含远端最新提交），无需拉取 ({after_s})",
                                                req.config.repo_rel,
                                                pulled.branch,
                                                pulled.ahead_count
                                            ));
                                        } else {
                                            emit_log(format!(
                                                "[{}] 主检出分支「{}」已是最新 ({after_s})",
                                                req.config.repo_rel, pulled.branch
                                            ));
                                        }
                                    }
                                }
                                let (br, oid, dirty) = gitspace_git::head_status(path)?;
                                rec.branch = br;
                                rec.commit_oid = oid.unwrap_or_default();
                                rec.dirty = dirty;
                                Ok((path.clone(), None, None))
                            }
                            CicdSource::LocalBranch { branch } => {
                                let tmp_dir = ctx.tmp_root.join(&run_id).join(&req.config.id);
                                emit_log(format!(
                                    "[{}] 为本地分支「{branch}」创建隔离构建工作树…",
                                    req.config.repo_rel
                                ));
                                let oid = gitspace_git::add_detached_worktree(
                                    &req.repo_root,
                                    &tmp_dir,
                                    branch,
                                )?;
                                rec.branch = branch.clone();
                                rec.commit_oid = oid;
                                rec.dirty = false;
                                let guard = TempWorktreeGuard {
                                    repo_root: req.repo_root.clone(),
                                    dir: tmp_dir.clone(),
                                };
                                Ok((tmp_dir, Some(guard), None))
                            }
                            CicdSource::DevBranchLatest {
                                remote,
                                branch,
                                fetch_remote,
                                checkout_strategy,
                            } => {
                                let target_repo = match checkout_strategy {
                                    ReleaseCheckoutStrategy::ReusableDeployDir { path, .. } => {
                                        path.as_path()
                                    }
                                    _ => req.repo_root.as_path(),
                                };
                                let dev_oid = if *fetch_remote {
                                    emit_log(format!(
                                        "[{}] 拉取远端分支 {remote}/{branch} 最新提交…",
                                        req.config.repo_rel
                                    ));
                                    {
                                        let guard = fail_abort_ref.map(|fa| {
                                            CombinedCancelGuard::spawn(
                                                Arc::clone(&cancel),
                                                Arc::clone(fa),
                                            )
                                        });
                                        let flag = guard
                                            .as_ref()
                                            .map_or(cancel.as_ref(), CombinedCancelGuard::flag);
                                        gitspace_git::cicd::fetch_remote_branch_with_cancel(
                                            target_repo,
                                            remote,
                                            branch,
                                            Some(flag),
                                        )?
                                    }
                                } else {
                                    resolve_commit_oid(target_repo, branch)?
                                };
                                rec.base_dev_oid = Some(dev_oid.clone());
                                rec.branch = branch.clone();
                                rec.commit_oid = dev_oid.clone();
                                rec.dirty = false;

                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演：开发分支 {branch} -> {}",
                                        req.config.repo_rel,
                                        &dev_oid[..dev_oid.len().min(8)]
                                    ));
                                    return Ok((target_repo.to_path_buf(), None, None));
                                }

                                match checkout_strategy {
                                    ReleaseCheckoutStrategy::ReusableDeployDir {
                                        path,
                                        allow_clean_reset,
                                    } => {
                                        ensure_safe_reusable_dir(
                                            path,
                                            &req.repo_root,
                                            *allow_clean_reset,
                                        )?;
                                        sync_reusable_deploy_dir(
                                            path,
                                            branch,
                                            &dev_oid,
                                            *allow_clean_reset,
                                        )?;
                                        Ok((path.clone(), None, None))
                                    }
                                    ReleaseCheckoutStrategy::IsolatedWorktree {
                                        keep_worktree,
                                    } => {
                                        let tmp_dir =
                                            ctx.tmp_root.join(&run_id).join(&req.config.id);
                                        add_detached_worktree_at_oid(
                                            &req.repo_root,
                                            &tmp_dir,
                                            &dev_oid,
                                        )?;
                                        let guard = (!keep_worktree).then(|| TempWorktreeGuard {
                                            repo_root: req.repo_root.clone(),
                                            dir: tmp_dir.clone(),
                                        });
                                        Ok((tmp_dir, guard, None))
                                    }
                                    ReleaseCheckoutStrategy::InPlaceCheckout => {
                                        if dirty_policy == DirtyBranchPolicy::DiscardAndContinue {
                                            if is_aborted(
                                                &cancel,
                                                fail_abort_ref.map(Arc::as_ref),
                                            ) {
                                                return Err(io::Error::new(
                                                    io::ErrorKind::Interrupted,
                                                    "已中止",
                                                ));
                                            }
                                            let (_, _, dirty) =
                                                gitspace_git::head_status(&req.repo_root)?;
                                            if dirty {
                                                gitspace_git::cicd::discard_worktree_changes(
                                                    &req.repo_root,
                                                )?;
                                                emit_log(format!(
                                                    "[{}] 原地检出前按策略已丢弃工作区变更（保留 .gitignore 依赖缓存）",
                                                    req.config.repo_rel
                                                ));
                                            }
                                        }
                                        let head = sync_reusable_deploy_dir(
                                            &req.repo_root,
                                            branch,
                                            &dev_oid,
                                            false,
                                        )?;
                                        rec.commit_oid = head;
                                        Ok((req.repo_root.clone(), None, None))
                                    }
                                }
                            }
                            CicdSource::SelectiveReleaseBranch {
                                remote,
                                dev_branch,
                                fetch_remote,
                                new_branch,
                                dropped_oids,
                                keep_branch,
                                checkout_strategy,
                            } => {
                                let target_repo = match checkout_strategy {
                                    ReleaseCheckoutStrategy::ReusableDeployDir { path, .. } => {
                                        path.as_path()
                                    }
                                    _ => req.repo_root.as_path(),
                                };
                                let dev_oid = if *fetch_remote {
                                    emit_log(format!(
                                        "[{}] 拉取基准开发分支 {remote}/{dev_branch}…",
                                        req.config.repo_rel
                                    ));
                                    {
                                        let guard = fail_abort_ref.map(|fa| {
                                            CombinedCancelGuard::spawn(
                                                Arc::clone(&cancel),
                                                Arc::clone(fa),
                                            )
                                        });
                                        let flag = guard
                                            .as_ref()
                                            .map_or(cancel.as_ref(), CombinedCancelGuard::flag);
                                        gitspace_git::cicd::fetch_remote_branch_with_cancel(
                                            target_repo,
                                            remote,
                                            dev_branch,
                                            Some(flag),
                                        )?
                                    }
                                } else {
                                    resolve_commit_oid(target_repo, dev_branch)?
                                };
                                rec.base_dev_oid = Some(dev_oid.clone());
                                rec.release_branch = Some(new_branch.clone());
                                rec.dropped_commits = dropped_oids.clone();

                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演：将基于 {dev_branch} ({}) 新建发布分支 {new_branch}（剔除 {} 笔）",
                                        req.config.repo_rel,
                                        &dev_oid[..dev_oid.len().min(8)],
                                        dropped_oids.len()
                                    ));
                                    rec.branch = new_branch.clone();
                                    rec.commit_oid = dev_oid;
                                    return Ok((target_repo.to_path_buf(), None, None));
                                }

                                if matches!(
                                    checkout_strategy,
                                    ReleaseCheckoutStrategy::InPlaceCheckout
                                ) && dirty_policy == DirtyBranchPolicy::DiscardAndContinue
                                {
                                    if is_aborted(&cancel, fail_abort_ref.map(Arc::as_ref)) {
                                        return Err(io::Error::new(
                                            io::ErrorKind::Interrupted,
                                            "已中止",
                                        ));
                                    }
                                    let (_, _, dirty) = gitspace_git::head_status(&req.repo_root)?;
                                    if dirty {
                                        gitspace_git::cicd::discard_worktree_changes(
                                            &req.repo_root,
                                        )?;
                                        emit_log(format!(
                                            "[{}] 原地创建发布分支前按策略已丢弃工作区变更（保留 .gitignore 依赖缓存）",
                                            req.config.repo_rel
                                        ));
                                    }
                                }
                                let recent = list_recent_commits(target_repo, &dev_oid, 200)?;
                                let tmp_dir = ctx.tmp_root.join(&run_id).join(&req.config.id);
                                let git_mode = to_git_checkout_mode(
                                    checkout_strategy,
                                    &req.repo_root,
                                    &tmp_dir,
                                )?;
                                let drop_set: BTreeSet<String> =
                                    dropped_oids.iter().cloned().collect();
                                emit_log(format!(
                                    "[{}] 组装发布分支 {new_branch}（剔除 {} 笔，策略：{}）…",
                                    req.config.repo_rel,
                                    drop_set.len(),
                                    checkout_strategy.label()
                                ));
                                match assemble_selective_release_branch(
                                    &req.repo_root,
                                    &git_mode,
                                    &dev_oid,
                                    &recent,
                                    &drop_set,
                                    new_branch,
                                    true,
                                )? {
                                    ReleaseBranchOutcome::Ready {
                                        branch,
                                        oid,
                                        work_dir,
                                        picked_oids,
                                        dropped_oids,
                                        ..
                                    } => {
                                        rec.branch = branch.clone();
                                        rec.commit_oid = oid;
                                        rec.included_commits = picked_oids;
                                        rec.dropped_commits = dropped_oids;
                                        let guard = match checkout_strategy {
                                            ReleaseCheckoutStrategy::IsolatedWorktree {
                                                keep_worktree: false,
                                            } => Some(TempWorktreeGuard {
                                                repo_root: req.repo_root.clone(),
                                                dir: work_dir.clone(),
                                            }),
                                            _ => None,
                                        };
                                        let cleanup_branch = (!keep_branch)
                                            .then(|| (target_repo.to_path_buf(), branch));
                                        Ok((work_dir, guard, cleanup_branch))
                                    }
                                    ReleaseBranchOutcome::Conflict(cf) => Err(io::Error::other(
                                        format!(
                                            "挑提交冲突：{}（{}），冲突文件：{}",
                                            &cf.commit_oid[..cf.commit_oid.len().min(8)],
                                            cf.subject,
                                            cf.conflict_files.join(", ")
                                        ),
                                    )),
                                }
                            }
                        }
                    })();

                    let (work_dir, tmp_guard, cleanup_branch) = match prep_res {
                        Ok(tuple) => tuple,
                        Err(e) => {
                            let msg = e.to_string();
                            let is_int = e.kind() == io::ErrorKind::Interrupted;
                            if is_int {
                                rec.stage = TargetStage::Cancelled;
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                    rec.error = Some("用户中止".into());
                                } else {
                                    let reason = read_first_failed()
                                        .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                        .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                    rec.error = Some(reason);
                                }
                            } else {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                                mark_target_failed(&req.config.label);
                            }
                            rec.elapsed_ms = started.elapsed().as_millis() as u64;
                            emit_target(idx, &rec);
                            emit_log(format!(
                                "[{}] {}",
                                req.config.repo_rel,
                                if is_int {
                                    rec.error.clone().unwrap_or_else(|| "已中止".into())
                                } else {
                                    format!("源准备失败：{msg}")
                                }
                            ));
                            mark_build_done(idx, false, is_int);
                            continue;
                        }
                    };

                    // 非临时隔离目录且配置了 `git.generated_files` 时，构建前记录洁净快照，
                    // 离开本目标构建+制品校验作用域（含失败/中止）后仅还原新变脏的生成文件。
                    let gen_patterns = ctx
                        .generated_files_by_repo
                        .get(&req.config.repo_rel)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let track_generated = tmp_guard.is_none()
                        && !gen_patterns.is_empty()
                        && !matches!(mode, CicdRunMode::DryRun | CicdRunMode::DeployOnly);
                    let pre_build_dirty_gen = if track_generated {
                        crate::cicd::snapshot_dirty_generated_paths(&work_dir, gen_patterns)
                    } else {
                        BTreeSet::new()
                    };
                    struct GenRestoreGuard<'a> {
                        active: bool,
                        dir: PathBuf,
                        patterns: &'a [String],
                        pre_dirty: &'a BTreeSet<String>,
                        repo_rel: &'a str,
                        emit: &'a dyn Fn(String),
                    }
                    impl Drop for GenRestoreGuard<'_> {
                        fn drop(&mut self) {
                            if !self.active {
                                return;
                            }
                            let restored = crate::cicd::restore_newly_dirty_generated_paths(
                                &self.dir,
                                self.patterns,
                                self.pre_dirty,
                            );
                            if !restored.is_empty() {
                                (self.emit)(format!(
                                    "[{}] 构建后已自动还原 {} 个生成文件：{}",
                                    self.repo_rel,
                                    restored.len(),
                                    restored.join(", ")
                                ));
                            }
                        }
                    }
                    let _gen_restore_guard = GenRestoreGuard {
                        active: track_generated,
                        dir: work_dir.clone(),
                        patterns: gen_patterns,
                        pre_dirty: &pre_build_dirty_gen,
                        repo_rel: &req.config.repo_rel,
                        emit: &emit_log,
                    };

                    // Stage 3: 构建打包（支持纯 Rust 内容指纹缓存；DeployOnly 模式跳过构建）
                    let is_deploy_only = mode == CicdRunMode::DeployOnly;
                    let cache_active = req.config.use_build_cache
                        && mode != CicdRunMode::DryRun
                        && !is_deploy_only;
                    let cache_dir = ctx.cache_root.join(&req.config.id);
                    let mut cache_key: Option<String> = None;
                    let mut restored_artifact: Option<PathBuf> = None;

                    if cache_active
                        && !req.config.build_cmd.is_empty()
                        && let Ok(key) = compute_build_cache_key(
                            &work_dir,
                            &req.config.id,
                            &req.config.pre_build_cmd,
                            &req.config.build_cmd,
                            &req.config.artifact_path,
                        )
                    {
                        let ext = if req.config.package_as_zip {
                            "zip"
                        } else {
                            Path::new(&req.config.artifact_path)
                                .extension()
                                .and_then(|s| s.to_str())
                                .filter(|s| !s.is_empty() && !s.contains('*'))
                                .unwrap_or("bin")
                        };
                        let dst = run_artifact_dir
                            .join(&req.config.id)
                            .join(format!("cached.{ext}"));
                        if restore_cached_artifact(&cache_dir, &key, &dst) {
                            rec.cache_hit = true;
                            restored_artifact = Some(dst);
                            emit_log(format!(
                                "[{}] 命中构建指纹缓存，跳过编译",
                                req.config.repo_rel
                            ));
                        } else {
                            cache_key = Some(key);
                        }
                    }

                    if mode != CicdRunMode::DryRun
                        && !is_deploy_only
                        && !req.config.build_cmd.is_empty()
                        && restored_artifact.is_none()
                    {
                        rec.stage = TargetStage::Building;
                        emit_target(idx, &rec);
                        let effective_workers = req
                            .config
                            .workers_override
                            .unwrap_or(resources.build_workers)
                            .clamp(1, 8);
                        let preflight_steps = resolve_js_preflight_commands(
                            &work_dir,
                            &req.config.build_cmd,
                            &req.config.pre_build_cmd,
                            effective_workers,
                        );
                        let mut preflight_err: Option<io::Error> = None;
                        if !preflight_steps.is_empty() {
                            let canon_dir = work_dir
                                .canonicalize()
                                .unwrap_or_else(|_| work_dir.clone());
                            let dir_guard_arc = preflight_guards
                                .lock()
                                .ok()
                                .map(|mut map| {
                                    Arc::clone(
                                        map.entry(canon_dir)
                                            .or_insert_with(|| Arc::new(Mutex::new(BTreeSet::new()))),
                                    )
                                });
                            if let Some(dir_arc) = dir_guard_arc
                                && let Ok(mut completed_steps) = dir_arc.lock()
                            {
                                for (step_label, step_argv) in preflight_steps {
                                    if completed_steps.contains(&step_argv) {
                                        emit_log(format!(
                                            "[{}] 复用已完成前置步骤 · {step_label}",
                                            req.config.repo_rel
                                        ));
                                        continue;
                                    }
                                    emit_log(format!(
                                        "[{}] {step_label} · {}",
                                        req.config.repo_rel,
                                        step_argv.join(" ")
                                    ));
                                    if let Err(e) = run_streaming_cmd(
                                        &step_argv,
                                        &work_dir,
                                        &resources,
                                        Some(&req.config),
                                        &ctx.toolchain,
                                        &extra_tool_bins,
                                        target_log_path.as_deref(),
                                        true,
                                        &active_scrubber,
                                        &cancel,
                                        fail_abort_ref,
                                        &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                                    ) {
                                        preflight_err = Some(e);
                                        break;
                                    }
                                    completed_steps.insert(step_argv);
                                }
                            }
                        }
                        if let Some(e) = preflight_err {
                            let is_int = e.kind() == io::ErrorKind::Interrupted;
                            if is_int {
                                rec.stage = TargetStage::Cancelled;
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                    rec.error = Some("用户中止".into());
                                } else {
                                    let reason = read_first_failed()
                                        .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                        .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                    rec.error = Some(reason);
                                }
                            } else {
                                mark_target_failed(&req.config.label);
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Building);
                                rec.error = Some(e.to_string());
                            }
                            rec.elapsed_ms = started.elapsed().as_millis() as u64;
                            emit_target(idx, &rec);
                            emit_log(format!(
                                "[{}] {}",
                                req.config.repo_rel,
                                if is_int {
                                    rec.error.clone().unwrap_or_else(|| "已中止".into())
                                } else {
                                    format!("前置构建未通过 · {e}")
                                }
                            ));
                            cleanup_prepared(vec![PreparedTarget {
                                idx,
                                work_dir,
                                artifact: None,
                                extra_artifact: None,
                                tmp_guard,
                                cleanup_branch,
                            }]);
                            mark_build_done(idx, false, is_int);
                            continue;
                        }
                        emit_log(format!(
                            "[{}] 执行构建 · {}",
                            req.config.repo_rel,
                            req.config.build_cmd.join(" ")
                        ));
                        if let Err(e) = run_streaming_cmd(
                            &req.config.build_cmd,
                            &work_dir,
                            &resources,
                            Some(&req.config),
                            &ctx.toolchain,
                            &extra_tool_bins,
                            target_log_path.as_deref(),
                            true,
                            &active_scrubber,
                            &cancel,
                            fail_abort_ref,
                            &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                        ) {
                            let is_int = e.kind() == io::ErrorKind::Interrupted;
                            if is_int {
                                rec.stage = TargetStage::Cancelled;
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                    rec.error = Some("用户中止".into());
                                } else {
                                    let reason = read_first_failed()
                                        .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                        .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                    rec.error = Some(reason);
                                }
                            } else {
                                mark_target_failed(&req.config.label);
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Building);
                                rec.error = Some(e.to_string());
                            }
                            rec.elapsed_ms = started.elapsed().as_millis() as u64;
                            emit_target(idx, &rec);
                            emit_log(format!(
                                "[{}] {}",
                                req.config.repo_rel,
                                if is_int {
                                    rec.error.clone().unwrap_or_else(|| "已中止".into())
                                } else {
                                    format!("构建未通过 · {e}")
                                }
                            ));
                            cleanup_prepared(vec![PreparedTarget {
                                idx,
                                work_dir,
                                artifact: None,
                                extra_artifact: None,
                                tmp_guard,
                                cleanup_branch,
                            }]);
                            mark_build_done(idx, false, is_int);
                            continue;
                        }
                        if req.include_extra && !req.config.extra_build_cmd.is_empty() {
                            emit_log(format!(
                                "[{}] 执行附属构建 · {}",
                                req.config.repo_rel,
                                req.config.extra_build_cmd.join(" ")
                            ));
                            if let Err(e) = run_streaming_cmd(
                                &req.config.extra_build_cmd,
                                &work_dir,
                                &resources,
                                Some(&req.config),
                                &ctx.toolchain,
                                &extra_tool_bins,
                                target_log_path.as_deref(),
                                true,
                                &active_scrubber,
                                &cancel,
                                fail_abort_ref,
                                &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                            ) {
                                let is_int = e.kind() == io::ErrorKind::Interrupted;
                                if is_int {
                                    rec.stage = TargetStage::Cancelled;
                                    if cancel.load(Ordering::Acquire) {
                                        any_cancelled.store(true, Ordering::SeqCst);
                                        rec.error = Some("用户中止".into());
                                    } else {
                                        let reason = read_first_failed()
                                            .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                            .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                        rec.error = Some(reason);
                                    }
                                } else {
                                    mark_target_failed(&req.config.label);
                                    rec.stage = TargetStage::Failed;
                                    rec.failed_stage = Some(TargetStage::Building);
                                    rec.error = Some(e.to_string());
                                }
                                rec.elapsed_ms = started.elapsed().as_millis() as u64;
                                emit_target(idx, &rec);
                                emit_log(format!(
                                    "[{}] {}",
                                    req.config.repo_rel,
                                    if is_int {
                                        rec.error.clone().unwrap_or_else(|| "已中止".into())
                                    } else {
                                        format!("附属构建未通过 · {e}")
                                    }
                                ));
                                cleanup_prepared(vec![PreparedTarget {
                                    idx,
                                    work_dir,
                                    artifact: None,
                                    extra_artifact: None,
                                    tmp_guard,
                                    cleanup_branch,
                                }]);
                                mark_build_done(idx, false, is_int);
                                continue;
                            }
                        }
                    }

                    // Stage 4: 制品解析、目录打包、权限规范化、软链与内容校验
                    rec.stage = TargetStage::Verifying;
                    emit_target(idx, &rec);
                    let mut main_art = None;
                    let mut extra_art = None;
                    if req.explicit_artifact.is_some() || !req.config.artifact_path.trim().is_empty() {
                        let verify_res = if let Some(explicit) = req.explicit_artifact.clone() {
                            verify_and_prepare_artifact(
                                &explicit,
                                None,
                                req.config.verify_archive,
                                req.config.forbid_symlinks,
                                req.config.verify_required_entry.as_deref(),
                                req.config.verify_entry_pattern.as_deref(),
                            )
                        } else if let Some(cached) = restored_artifact.clone() {
                            verify_and_prepare_artifact(
                                &cached,
                                None,
                                req.config.verify_archive,
                                req.config.forbid_symlinks,
                                req.config.verify_required_entry.as_deref(),
                                req.config.verify_entry_pattern.as_deref(),
                            )
                        } else {
                            let zip_dest = (req.config.package_as_zip
                                && !matches!(mode, CicdRunMode::DryRun | CicdRunMode::DeployOnly))
                            .then(|| {
                                run_artifact_dir
                                    .join(&req.config.id)
                                    .join("dist.zip")
                            });
                            resolve_artifact(&work_dir, &req.config.artifact_path).and_then(|p| {
                                verify_and_prepare_artifact(
                                    &p,
                                    zip_dest.as_deref(),
                                    req.config.verify_archive,
                                    req.config.forbid_symlinks,
                                    req.config.verify_required_entry.as_deref(),
                                    req.config.verify_entry_pattern.as_deref(),
                                )
                            })
                        };

                        match verify_res {
                            Ok(ver) => {
                                rec.artifact_resolved = Some(ver.path.display().to_string());
                                rec.artifact_bytes = Some(ver.bytes);
                                rec.artifact_sha256 = ver.sha256.clone();
                                emit_log(format!(
                                    "[{}] 制品校验通过 · {} ({})",
                                    req.config.repo_rel,
                                    ver.path.display(),
                                    format_bytes(ver.bytes)
                                ));
                                // 构后双检输入指纹一致才写入缓存，避免编译期间改文件污染缓存。
                                if let Some(ref key) = cache_key
                                    && let Ok(after_key) = compute_build_cache_key(
                                        &work_dir,
                                        &req.config.id,
                                        &req.config.pre_build_cmd,
                                        &req.config.build_cmd,
                                        &req.config.artifact_path,
                                    )
                                {
                                    if &after_key == key {
                                        let _ = store_cached_artifact(&cache_dir, key, &ver.path);
                                    } else {
                                        emit_log(format!(
                                            "[{}] 构建期间输入发生变化，跳过缓存保存",
                                            req.config.repo_rel
                                        ));
                                    }
                                }
                                main_art = Some(ver.path);
                            }
                            Err(e) => {
                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演提示：{e}（正式构建后将重新生成并校验）",
                                        req.config.repo_rel
                                    ));
                                } else {
                                    rec.stage = TargetStage::Failed;
                                    rec.failed_stage = Some(TargetStage::Verifying);
                                    rec.error = Some(e.to_string());
                                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                                    emit_target(idx, &rec);
                                    emit_log(format!("[{}] 制品校验失败 · {e}", req.config.repo_rel));
                                    mark_target_failed(&req.config.label);
                                    cleanup_prepared(vec![PreparedTarget {
                                        idx,
                                        work_dir,
                                        artifact: None,
                                        extra_artifact: None,
                                        tmp_guard,
                                        cleanup_branch,
                                    }]);
                                    mark_build_done(idx, false, false);
                                    continue;
                                }
                            }
                        }
                    }

                    if req.include_extra && !req.config.extra_artifact_path.trim().is_empty() {
                        match resolve_artifact(&work_dir, &req.config.extra_artifact_path) {
                            Ok(p) => {
                                rec.extra_artifact_resolved = Some(p.display().to_string());
                                extra_art = Some(p);
                            }
                            Err(e) => {
                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演提示：附属产物 · {e}",
                                        req.config.repo_rel
                                    ));
                                } else {
                                    rec.stage = TargetStage::Failed;
                                    rec.failed_stage = Some(TargetStage::Verifying);
                                    rec.error = Some(format!("附属产物校验失败 · {e}"));
                                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                                    emit_target(idx, &rec);
                                    mark_target_failed(&req.config.label);
                                    cleanup_prepared(vec![PreparedTarget {
                                        idx,
                                        work_dir,
                                        artifact: None,
                                        extra_artifact: None,
                                        tmp_guard,
                                        cleanup_branch,
                                    }]);
                                    mark_build_done(idx, false, false);
                                    continue;
                                }
                            }
                        }
                    }

                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                    if mode == CicdRunMode::BuildOnly {
                        rec.stage = TargetStage::Passed;
                        if let Some(ref w) = writer {
                            w.write_meta(&DeployMetaLine {
                                env: env.id.clone(),
                                mode: mode.key().into(),
                                target: rec.id.clone(),
                                repo: rec.repo_rel.clone(),
                                branch: rec.branch.clone(),
                                commit: rec.commit_oid.clone(),
                                base_oid: rec.base_dev_oid.clone(),
                                release_branch: rec.release_branch.clone(),
                                included: rec.included_commits.clone(),
                                dropped: rec.dropped_commits.clone(),
                                passed: true,
                            });
                        }
                    }
                    emit_target(idx, &rec);

                    if let Ok(mut list) = prepared_slot.lock() {
                        list.push(PreparedTarget {
                            idx,
                            work_dir,
                            artifact: main_art,
                            extra_artifact: extra_art,
                            tmp_guard,
                            cleanup_branch,
                        });
                    }
                    mark_build_done(idx, true, false);
                }
            });
        }
    });

    let mut prepared = prepared_slot.into_inner().unwrap_or_default();
    let mut deploy_pos = vec![usize::MAX; requests.len()];
    for (pos, &idx) in deploy_plan.ordered_indices.iter().enumerate() {
        deploy_pos[idx] = pos;
    }
    prepared.sort_by_key(|p| (deploy_pos[p.idx], p.idx));
    let build_all_ok = !any_failed.load(Ordering::Relaxed);
    let mut cancelled = any_cancelled.load(Ordering::Relaxed);

    if mode == CicdRunMode::BuildOnly {
        cleanup_prepared(prepared);
        let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
        let passed = build_all_ok && !cancelled;
        emit_log(format!(
            "=== 构建阶段结束 · {} ===",
            if passed {
                "全部通过"
            } else if cancelled {
                "已中止"
            } else {
                "存在失败目标"
            }
        ));
        return finish(passed, cancelled);
    }

    // 全构建闸门：任一目标构建/校验失败或中止时，不进入任何目标的上传与发布阶段。
    if (!build_all_ok || cancelled)
        && matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly)
    {
        let failed_names: Vec<String> = records
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|r| r.stage == TargetStage::Failed)
                    .map(|r| r.label.clone())
                    .collect()
            })
            .unwrap_or_default();
        let msg = if cancelled {
            "用户中止，已取消发布阶段".to_owned()
        } else if failed_names.is_empty() {
            "存在构建或校验失败目标，已拦截全部发布（可点击「重试失败」）".to_owned()
        } else if mode == CicdRunMode::DeployOnly {
            format!(
                "制品校验已通过，因「{}」失败，发布闸门已拦截本次发布",
                failed_names.join("、")
            )
        } else {
            format!(
                "构建已通过，因「{}」失败，发布闸门已拦截本次发布",
                failed_names.join("、")
            )
        };
        emit_log(format!("[闸门] {msg}"));
        for p in &prepared {
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(p.idx).cloned())
                .unwrap_or_default();
            rec.stage = TargetStage::Skipped;
            rec.error = Some(msg.clone());
            emit_target(p.idx, &rec);
        }
        cleanup_prepared(prepared);
        let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
        return finish(false, cancelled);
    }

    // Stage 5: 原生服务器 CD（并发上传 → 全上传闸门 → 串行远端部署 + 健康探针）或兼容旧发布脚本
    let mut deploy_all_ok = build_all_ok;
    let is_dry = mode == CicdRunMode::DryRun;

    if let Some(ref server) = env.server
        && !is_dry
    {
        let staging_guard = RemoteStagingGuard::new(
            server.clone(),
            env_creds.clone(),
            ctx.cd_tools.clone(),
            Arc::clone(&active_scrubber),
            server.keep_uploaded_artifact,
        );
        let mut upload_items: Vec<UploadItem> = Vec::new();
        for p in &prepared {
            let req = &requests[p.idx];
            if !req.config.deploy_cmd_override.is_empty() {
                continue;
            }
            // Fail-Closed：旧版原生 SSH/SCP CD 无法发布附属产物（如 WGT 更新包），严禁静默跳过误报成功。
            if req.include_extra {
                let msg = format!(
                    "目标「{}」勾选了附属产物（{}），但旧版原生 SSH/SCP 路径不包含该产物的清洗打包与 HTTP 更新通知发布；请改用 DAG 编排中的独立 9 步 WGT 节点执行",
                    req.config.label,
                    req.config.extra_label.as_deref().unwrap_or("附属产物")
                );
                emit_log(format!("[{}] {msg}", req.config.repo_rel));
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                rec.stage = TargetStage::Failed;
                rec.failed_stage = Some(TargetStage::Deploying);
                rec.error = Some(msg);
                emit_target(p.idx, &rec);
                staging_guard.cleanup_now();
                cleanup_prepared(prepared);
                let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
                return finish(false, cancelled);
            }
            let Some(ref local_art) = p.artifact else {
                continue;
            };
            let ext = local_art
                .extension()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| format!(".{s}"))
                .unwrap_or_default();
            let safe_tid: String = req
                .config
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
            let upload_root = if upload_root.is_empty() {
                "/"
            } else {
                upload_root
            };
            let remote_staged = format!(
                "{}/gitspace-{}-{}-{}{ext}",
                if upload_root == "/" { "" } else { upload_root },
                env.id,
                run_id,
                safe_tid
            );
            let upload_log_path = writer.as_ref().map(|w| w.upload_log_path(&req.config.id));
            upload_items.push(UploadItem {
                idx: p.idx,
                target_id: req.config.id.clone(),
                repo_rel: req.config.repo_rel.clone(),
                local_artifact: local_art.clone(),
                remote_staged_path: remote_staged,
                upload_log_path,
            });
        }

        let (upload_ok, upload_cancelled, staged_map) = if upload_items.is_empty() {
            (true, false, BTreeMap::new())
        } else {
            emit_log(format!(
                "=== 开始并发上传 · 目标 {} 个 · 上传并发 {} ===",
                upload_items.len(),
                resources.upload_jobs.clamp(1, 6)
            ));
            cd::upload_artifacts_parallel_with_policy(
                &upload_items,
                resources.upload_jobs,
                resources.background_nice,
                ctx.fail_fast,
                server,
                &env_creds,
                &ctx.cd_tools,
                &active_scrubber,
                &staging_guard,
                &cancel,
                &|idx, staged| {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Uploading;
                    rec.remote_staged_path = Some(staged.to_owned());
                    rec.upload_log_path = writer
                        .as_ref()
                        .map(|w| w.upload_log_path(&rec.id).display().to_string());
                    emit_target(idx, &rec);
                },
                &|idx, res, elapsed| {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.elapsed_ms += elapsed;
                    match res {
                        Ok(staged) => {
                            rec.stage = TargetStage::Uploaded;
                            rec.remote_staged_path = Some(staged);
                            emit_log(format!("[{}] 上传完成，等待按序部署", rec.repo_rel));
                        }
                        Err(msg) => {
                            rec.stage = if msg.contains("中止") {
                                TargetStage::Cancelled
                            } else if msg.contains("跳过") {
                                TargetStage::Skipped
                            } else {
                                rec.failed_stage = Some(TargetStage::Uploading);
                                TargetStage::Failed
                            };
                            rec.error = Some(msg.clone());
                            emit_log(format!("[{}] 上传未通过 · {msg}", rec.repo_rel));
                        }
                    }
                    emit_target(idx, &rec);
                },
                &|line| emit_log(line),
            )
        };

        if upload_cancelled {
            cancelled = true;
        }
        // 全上传闸门：任一上传失败或取消时，清理远端暂存并阻断全部远端部署。
        if !upload_ok || upload_cancelled {
            let msg = if upload_cancelled {
                "用户中止，已清理远端暂存并取消全部发布"
            } else {
                "存在上传失败目标，已清理远端暂存并阻断全部远端部署"
            };
            emit_log(format!("[上传闸门] {msg}"));
            for p in &prepared {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                if matches!(
                    rec.stage,
                    TargetStage::Uploading | TargetStage::Uploaded | TargetStage::Verifying
                ) {
                    rec.stage = TargetStage::Skipped;
                    rec.error = Some(msg.into());
                    emit_target(p.idx, &rec);
                }
            }
            staging_guard.cleanup_now();
            cleanup_prepared(prepared);
            let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
            return finish(false, cancelled);
        }

        // Stage 5b: 按发布拓扑编排顺序串行远端部署与健康检查
        let deploy_seq_labels: Vec<String> = prepared
            .iter()
            .map(|p| {
                let req = &requests[p.idx];
                format!(
                    "{}({})",
                    req.config.label,
                    pipeline::effective_deploy_stage(&req.config).short_label()
                )
            })
            .collect();
        if !deploy_seq_labels.is_empty() {
            emit_log(format!(
                "=== 开始按编排顺序串行远端部署：{} ===",
                deploy_seq_labels.join(" → ")
            ));
        }
        let mut deployed_labels: Vec<String> = Vec::new();
        let mut aborted_reason: Option<(bool, String)> = None;
        for p in &prepared {
            let idx = p.idx;
            let req = &requests[idx];
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                rec.stage = TargetStage::Cancelled;
                rec.error = Some("用户中止".into());
                emit_target(idx, &rec);
                aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                break;
            }
            if !req.config.deploy_cmd_override.is_empty() {
                // 单仓自定义本地发布脚本覆写
                let art_str = p
                    .artifact
                    .as_ref()
                    .map(|a| a.display().to_string())
                    .unwrap_or_else(|| req.config.artifact_path.clone());
                let extra_str = p
                    .extra_artifact
                    .as_ref()
                    .map(|a| a.display().to_string())
                    .unwrap_or_default();
                let argv = expand_deploy_args(
                    &req.config.deploy_cmd_override,
                    &env.id,
                    &req.config.deploy_target_key,
                    &art_str,
                    &extra_str,
                    &p.work_dir.display().to_string(),
                    &rec.branch,
                    &rec.commit_oid,
                    false,
                );
                rec.stage = TargetStage::Deploying;
                emit_target(idx, &rec);
                let started = Instant::now();
                let cd_log = writer.as_ref().map(|w| w.cd_log_path(&req.config.id));
                rec.cd_log_path = cd_log.as_ref().map(|d| d.display().to_string());
                match run_streaming_cmd(
                    &argv,
                    &p.work_dir,
                    &resources,
                    Some(&req.config),
                    &ctx.toolchain,
                    &extra_tool_bins,
                    cd_log.as_deref(),
                    false,
                    &active_scrubber,
                    &cancel,
                    None,
                    &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                ) {
                    Ok(()) => {
                        rec.stage = TargetStage::Passed;
                        rec.cd_exit_code = Some(0);
                        rec.elapsed_ms += started.elapsed().as_millis() as u64;
                        deployed_labels.push(rec.label.clone());
                        if let Some(ref w) = writer {
                            w.write_meta(&DeployMetaLine {
                                env: env.id.clone(),
                                mode: mode.key().into(),
                                target: rec.id.clone(),
                                repo: rec.repo_rel.clone(),
                                branch: rec.branch.clone(),
                                commit: rec.commit_oid.clone(),
                                base_oid: rec.base_dev_oid.clone(),
                                release_branch: rec.release_branch.clone(),
                                included: rec.included_commits.clone(),
                                dropped: rec.dropped_commits.clone(),
                                passed: true,
                            });
                        }
                        emit_target(idx, &rec);
                    }
                    Err(e) => {
                        if e.kind() == io::ErrorKind::Interrupted {
                            cancelled = true;
                            rec.stage = TargetStage::Cancelled;
                            aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                        } else {
                            deploy_all_ok = false;
                            rec.stage = TargetStage::Failed;
                            rec.failed_stage = Some(TargetStage::Deploying);
                            aborted_reason = Some((
                                false,
                                format!(
                                    "因前置目标「{}」发布失败已阻断后续部署，已清理远端暂存",
                                    req.config.label
                                ),
                            ));
                        }
                        rec.error = Some(e.to_string());
                        rec.elapsed_ms += started.elapsed().as_millis() as u64;
                        emit_target(idx, &rec);
                        break;
                    }
                }
                continue;
            }
            let Some(staged_path) = staged_map.get(&idx) else {
                emit_log(format!(
                    "[{}] 跳过远端发布（无待上传产物）",
                    req.config.repo_rel
                ));
                rec.stage = TargetStage::Skipped;
                rec.error = Some("未找到可上传产物".into());
                deploy_all_ok = false;
                emit_target(idx, &rec);
                continue;
            };
            let cd_log = writer.as_ref().map(|w| w.cd_log_path(&req.config.id));
            rec.cd_log_path = cd_log.as_ref().map(|d| d.display().to_string());
            rec.stage = TargetStage::Deploying;
            emit_target(idx, &rec);
            emit_log(format!(
                "[{}] 执行远端 CD 部署（串行）…",
                req.config.repo_rel
            ));
            let started = Instant::now();
            match deploy_remote_target_with_tail(
                server,
                &env_creds,
                &ctx.cd_tools,
                &active_scrubber,
                &env.id,
                &req.config.deploy_target_key,
                staged_path,
                req.config.remote_dest_path.as_deref(),
                req.config.remote_script_override.as_deref(),
                &req.config.remote_script_args_override,
                &rec.branch,
                &rec.commit_oid,
                cd_log.as_deref(),
                &cancel,
                &|line| emit_log(format!("[{}][CD] {line}", req.config.repo_rel)),
            ) {
                Ok((0, _)) => {
                    rec.cd_exit_code = Some(0);
                    let health_url = req
                        .config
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
                    if let Some(url) = health_url
                        && let Err(he) = wait_for_http_health(
                            url,
                            server.health_timeout_secs,
                            &ctx.cd_tools,
                            &cancel,
                            &|line| emit_log(format!("[{}][健康检查] {line}", req.config.repo_rel)),
                        )
                    {
                        if he.kind() == io::ErrorKind::Interrupted {
                            cancelled = true;
                            rec.stage = TargetStage::Cancelled;
                            aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                        } else {
                            deploy_all_ok = false;
                            rec.stage = TargetStage::Failed;
                            rec.failed_stage = Some(TargetStage::Deploying);
                            aborted_reason = Some((
                                false,
                                format!(
                                    "因前置目标「{}」健康检查失败已阻断后续部署，已清理远端暂存",
                                    req.config.label
                                ),
                            ));
                        }
                        rec.error = Some(he.to_string());
                        rec.elapsed_ms += started.elapsed().as_millis() as u64;
                        emit_target(idx, &rec);
                        break;
                    }
                    rec.stage = TargetStage::Passed;
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    deployed_labels.push(rec.label.clone());
                    if let Some(ref w) = writer {
                        w.write_meta(&DeployMetaLine {
                            env: env.id.clone(),
                            mode: mode.key().into(),
                            target: rec.id.clone(),
                            repo: rec.repo_rel.clone(),
                            branch: rec.branch.clone(),
                            commit: rec.commit_oid.clone(),
                            base_oid: rec.base_dev_oid.clone(),
                            release_branch: rec.release_branch.clone(),
                            included: rec.included_commits.clone(),
                            dropped: rec.dropped_commits.clone(),
                            passed: true,
                        });
                    }
                    emit_target(idx, &rec);
                }
                Ok((code, tail)) => {
                    deploy_all_ok = false;
                    rec.cd_exit_code = Some(code);
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Deploying);
                    let diag = describe_remote_failure("远端 CD 部署", code, &tail);
                    rec.error = Some(diag.clone());
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    emit_target(idx, &rec);
                    emit_log(format!("[{}] {diag}，已停止后续目标", req.config.repo_rel));
                    aborted_reason = Some((
                        false,
                        format!(
                            "因前置目标「{}」发布失败已阻断后续部署，已清理远端暂存",
                            req.config.label
                        ),
                    ));
                    break;
                }
                Err(e) => {
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    if is_int {
                        cancelled = true;
                        rec.stage = TargetStage::Cancelled;
                        aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                    } else {
                        deploy_all_ok = false;
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Deploying);
                        aborted_reason = Some((
                            false,
                            format!(
                                "因前置目标「{}」发布失败已阻断后续部署，已清理远端暂存",
                                req.config.label
                            ),
                        ));
                    }
                    rec.error = Some(e.to_string());
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    emit_target(idx, &rec);
                    break;
                }
            }
        }
        if let Some((is_cancel_abort, reason)) = aborted_reason {
            for p in &prepared {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                if matches!(
                    rec.stage,
                    TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Verifying
                        | TargetStage::Pending
                        | TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Deploying
                ) {
                    rec.stage = if is_cancel_abort {
                        TargetStage::Cancelled
                    } else {
                        TargetStage::Skipped
                    };
                    rec.error = Some(reason.clone());
                    emit_target(p.idx, &rec);
                }
            }
        }
        if deploy_all_ok && !cancelled {
            staging_guard.mark_succeeded();
        } else {
            staging_guard.cleanup_now();
            if deployed_labels.is_empty() {
                emit_log(
                    "[CD 原子性] 首个待发布目标未通过，已阻断后续目标部署并清理全部远端暂存制品（服务器未发生后续变更）。"
                        .into(),
                );
            } else {
                emit_log(format!(
                    "[CD 原子性提醒] 以下目标已完成远端部署：[{}]，因后续目标失败已阻断其余目标并清理剩余暂存制品；如需整体回退，请在「运维」抽屉执行对应模块 rollback。",
                    deployed_labels.join("、")
                ));
            }
        }
    } else if let Some(ref server) = env.server
        && is_dry
    {
        for p in &prepared {
            let idx = p.idx;
            let req = &requests[idx];
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            let plan = cd::validate_cd_target_plan(server, &env.id, &req.config);
            let detail = match plan {
                Ok(pl) => {
                    let mut segs = Vec::new();
                    if let Some(dest) = pl.resolved_dest {
                        segs.push(format!("落盘路径 {dest}"));
                    }
                    if let Some(cmd) = pl.command_preview {
                        segs.push(format!("远端命令 {cmd}"));
                    }
                    if segs.is_empty() {
                        format!("上传目录 {}", server.remote_upload_dir.trim())
                    } else {
                        segs.join(" · ")
                    }
                }
                Err(e) => format!("预检异常 · {e}"),
            };
            emit_log(format!(
                "[{}] 预演通过 · 目标服务器 {}@{}:{} · {detail}",
                req.config.repo_rel,
                server.user.trim(),
                server.host.trim(),
                server.port,
            ));
            rec.stage = TargetStage::Passed;
            emit_target(idx, &rec);
        }
    } else {
        let mut legacy_aborted: Option<(bool, String)> = None;
        for p in &prepared {
            let idx = p.idx;
            let req = &requests[idx];
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                rec.stage = TargetStage::Cancelled;
                rec.error = Some("用户中止".into());
                emit_target(idx, &rec);
                legacy_aborted = Some((true, "用户中止，已取消后续目标发布".into()));
                break;
            }
            let cmd_template: Option<Vec<String>> = if !req.config.deploy_cmd_override.is_empty() {
                Some(req.config.deploy_cmd_override.clone())
            } else if let Some(script) = env
                .deploy_script
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let mut v = vec![script.to_owned()];
                v.extend(env.deploy_args.clone());
                Some(v)
            } else {
                None
            };
            let Some(tpl) = cmd_template else {
                if is_dry {
                    emit_log(format!(
                        "[{}] 预演通过（未配置发布脚本，仅完成分支/工作树与环境预检）",
                        req.config.repo_rel
                    ));
                    rec.stage = TargetStage::Passed;
                } else {
                    emit_log(format!(
                        "[{}] 未配置发布脚本，已保留构建制品，请在环境或单仓配置中设置发布入口",
                        req.config.repo_rel
                    ));
                    rec.stage = TargetStage::Skipped;
                    rec.error = Some("未配置发布脚本".into());
                    deploy_all_ok = false;
                }
                emit_target(idx, &rec);
                continue;
            };
            let art_str = p
                .artifact
                .as_ref()
                .map(|a| a.display().to_string())
                .unwrap_or_else(|| req.config.artifact_path.clone());
            let extra_str = p
                .extra_artifact
                .as_ref()
                .map(|a| a.display().to_string())
                .unwrap_or_default();
            let argv = expand_deploy_args(
                &tpl,
                &env.id,
                &req.config.deploy_target_key,
                &art_str,
                &extra_str,
                &p.work_dir.display().to_string(),
                &rec.branch,
                &rec.commit_oid,
                is_dry,
            );
            rec.stage = TargetStage::Deploying;
            emit_target(idx, &rec);
            emit_log(format!(
                "[{}] {} · {}",
                req.config.repo_rel,
                if is_dry {
                    "执行预演命令"
                } else {
                    "执行发布命令"
                },
                argv.join(" ")
            ));
            let started = Instant::now();
            let target_log = writer.as_ref().map(|w| w.target_log_path(&req.config.id));
            match run_streaming_cmd(
                &argv,
                &p.work_dir,
                &resources,
                Some(&req.config),
                &ctx.toolchain,
                &extra_tool_bins,
                target_log.as_deref(),
                false,
                &active_scrubber,
                &cancel,
                None,
                &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
            ) {
                Ok(()) => {
                    rec.stage = TargetStage::Passed;
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    if let Some(ref w) = writer {
                        w.write_meta(&DeployMetaLine {
                            env: env.id.clone(),
                            mode: mode.key().into(),
                            target: rec.id.clone(),
                            repo: rec.repo_rel.clone(),
                            branch: rec.branch.clone(),
                            commit: rec.commit_oid.clone(),
                            base_oid: rec.base_dev_oid.clone(),
                            release_branch: rec.release_branch.clone(),
                            included: rec.included_commits.clone(),
                            dropped: rec.dropped_commits.clone(),
                            passed: true,
                        });
                    }
                    emit_target(idx, &rec);
                }
                Err(e) => {
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    if is_int {
                        cancelled = true;
                        rec.stage = TargetStage::Cancelled;
                        legacy_aborted = Some((true, "用户中止，已取消后续目标发布".into()));
                    } else {
                        deploy_all_ok = false;
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Deploying);
                        legacy_aborted = Some((
                            false,
                            format!("因前置目标「{}」发布失败已阻断后续发布", req.config.label),
                        ));
                    }
                    rec.error = Some(e.to_string());
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    emit_target(idx, &rec);
                    emit_log(format!(
                        "[{}] 发布未通过 · {e}（已停止后续目标）",
                        req.config.repo_rel
                    ));
                    break;
                }
            }
        }
        if let Some((is_cancel_abort, reason)) = legacy_aborted {
            for p in &prepared {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                if matches!(
                    rec.stage,
                    TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Verifying
                        | TargetStage::Pending
                        | TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Deploying
                ) {
                    rec.stage = if is_cancel_abort {
                        TargetStage::Cancelled
                    } else {
                        TargetStage::Skipped
                    };
                    rec.error = Some(reason.clone());
                    emit_target(p.idx, &rec);
                }
            }
        }
    }

    cleanup_prepared(prepared);
    let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
    let passed = build_all_ok && deploy_all_ok && !cancelled;
    emit_log(format!(
        "=== {}结束 · {} ===",
        mode.label(),
        if passed {
            "全部通过"
        } else if cancelled {
            "已中止"
        } else {
            "存在失败或待处理项"
        }
    ));
    finish(passed, cancelled)
}
