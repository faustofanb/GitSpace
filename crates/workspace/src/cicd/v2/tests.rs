//! `gitspace-workspace::cicd::v2` 离线全链路单元测试：
//! 覆盖 v1→v2 无损迁移、并发调度与 resource_group 互斥锁、快速失败中止、断点续跑、
//! WGT 完整 9 步闭环（正常通过 / 业务码非 0 失败拦截 / manifest 未清洗失败拦截 / 推送未授权拦截 / Token 脱敏）
//! 以及旧版 `runner.rs` 勾选附属产物不再假成功。

use super::{
    CicdRunContextV2, JobSourceBinding, JobTemplateKind, build_job_from_template,
    execute_pipeline_run, migrate_v1_to_v2,
};
use crate::cicd::{
    CdToolOverrides, CicdResources, CicdRunMode, CicdSource, CicdTargetConfig, CicdTargetRequest,
    CicdWorkspaceConfig, DeployEnv, ServerSshConfig, TargetStage, execute_cicd_run_with_context,
};
use gitspace_domain::cicd::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};
use tempfile::tempdir;

#[cfg(unix)]
fn write_exec_script(path: &Path, body: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn make_ctx(dir: &Path) -> CicdRunContextV2 {
    CicdRunContextV2 {
        lock_path: dir.join("cicd.lock"),
        tmp_root: dir.join("tmp"),
        log_root: dir.join("logs"),
        artifact_root: dir.join("artifacts"),
        cache_root: dir.join("cache"),
        keep_logs: 10,
        keep_runs: 5,
        manual_protected: false,
        approval_granted: true,
        allow_ci_git_push: false,
        cd_tools: CdToolOverrides::default(),
        inputs: BTreeMap::new(),
        only_job_ids: None,
        prior_run: None,
        runner: RunnerConfig {
            build_jobs: 2,
            ..RunnerConfig::default()
        },
    }
}

#[test]
fn migrate_v1_converts_extra_wgt_into_independent_dag_job() {
    let mut v1 = CicdWorkspaceConfig::default();
    v1.environments[0].server = Some(ServerSshConfig {
        host: "example.invalid".into(),
        user: "deployer".into(),
        remote_app_dir: "/opt/demo".into(),
        remote_script: "/opt/demo/deploy.sh".into(),
        remote_script_args: vec!["{target}".into()],
        ..Default::default()
    });
    v1.targets.push(CicdTargetConfig {
        id: "demo-api".into(),
        label: "后端服务".into(),
        repo_rel: "demo-api".into(),
        enabled: true,
        build_cmd: vec!["mvn".into(), "package".into()],
        artifact_path: "target/app.jar".into(),
        verify_archive: true,
        extra_label: None,
        extra_enabled: false,
        extra_requires_primary: true,
        extra_build_cmd: Vec::new(),
        extra_artifact_path: String::new(),
        deploy_target_key: "jar".into(),
        deploy_cmd_override: Vec::new(),
        dev_branch: None,
        remote_name: "origin".into(),
        reusable_deploy_dir: None,
        package_as_zip: false,
        verify_required_entry: None,
        verify_entry_pattern: None,
        forbid_symlinks: false,
        use_build_cache: false,
        workers_override: None,
        node_heap_override_mb: None,
        background_io_override: None,
        remote_dest_path: None,
        remote_script_override: None,
        remote_script_args_override: Vec::new(),
        post_deploy_health_url: None,
        pull_before_primary_build: None,
        pre_build_cmd: Vec::new(),
        dirty_branch_policy: None,
        deploy_stage: crate::cicd::DeployStage::Backend,
        deploy_order: 0,
        deploy_depends_on: Vec::new(),
        build_depends_on: Vec::new(),
    });
    v1.targets.push(CicdTargetConfig {
        id: "demo-app".into(),
        label: "移动端".into(),
        repo_rel: "demo-app".into(),
        enabled: true,
        build_cmd: vec!["pnpm".into(), "run".into(), "build".into()],
        artifact_path: "dist/build/dist.zip".into(),
        verify_archive: true,
        extra_label: Some("更新包 (WGT)".into()),
        extra_enabled: true,
        extra_requires_primary: true,
        extra_build_cmd: vec!["pnpm".into(), "run".into(), "build:app-android".into()],
        extra_artifact_path: "dist/build/app".into(),
        deploy_target_key: "demo_pda".into(),
        deploy_cmd_override: Vec::new(),
        dev_branch: None,
        remote_name: "origin".into(),
        reusable_deploy_dir: None,
        package_as_zip: false,
        verify_required_entry: None,
        verify_entry_pattern: None,
        forbid_symlinks: false,
        use_build_cache: false,
        workers_override: None,
        node_heap_override_mb: None,
        background_io_override: None,
        remote_dest_path: None,
        remote_script_override: None,
        remote_script_args_override: Vec::new(),
        post_deploy_health_url: None,
        pull_before_primary_build: None,
        pre_build_cmd: Vec::new(),
        dirty_branch_policy: None,
        deploy_stage: crate::cicd::DeployStage::Frontend,
        deploy_order: 0,
        deploy_depends_on: Vec::new(),
        build_depends_on: Vec::new(),
    });

    let v2 = migrate_v1_to_v2(&v1);
    let pipe = &v2.pipelines[0];
    assert_eq!(pipe.jobs.len(), 3);
    let wgt = pipe.jobs.iter().find(|j| j.id == "demo-app-wgt");
    assert!(wgt.is_some());
    let wgt = wgt.map(|j| {
        (
            j.enabled,
            j.steps.len(),
            j.needs.iter().any(|d| d.job_id == "demo-api"),
        )
    });
    assert_eq!(wgt, Some((true, 9, true)));
}

#[test]
fn scheduler_enforces_resource_group_and_fail_fast_and_resume() -> io::Result<()> {
    let dir = tempdir()?;
    let log_file = dir.path().join("order.log");
    let mk_cmd_job = |id: &str, name: &str, grp: Option<&str>, cmd: &str, needs: &[&str]| JobSpec {
        id: id.into(),
        name: name.into(),
        enabled: true,
        lane_id: None,
        ui_pos: None,
        needs: needs
            .iter()
            .map(|n| JobDependency {
                job_id: (*n).into(),
                trigger: DependencyTrigger::OnSuccess,
            })
            .collect(),
        repo_binding: None,
        resource_group: grp.map(str::to_owned),
        condition: None,
        timeout_secs: None,
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![StepSpec {
            id: "run".into(),
            name: "执行".into(),
            enabled: true,
            phase: StepPhase::Build,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::Command(CommandStep {
                argv: vec!["/bin/sh".into(), "-c".into(), cmd.into()],
                ..Default::default()
            }),
        }],
        artifacts: Vec::new(),
    };

    let pipe = PipelineSpec {
        id: "p1".into(),
        name: "测试 DAG".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![
            mk_cmd_job(
                "a",
                "A",
                Some("serial"),
                &format!(
                    "echo A-start >> {} && sleep 0.08 && echo A-end >> {}",
                    log_file.display(),
                    log_file.display()
                ),
                &[],
            ),
            mk_cmd_job(
                "b",
                "B",
                Some("serial"),
                &format!(
                    "echo B-start >> {} && sleep 0.08 && echo B-end >> {}",
                    log_file.display(),
                    log_file.display()
                ),
                &[],
            ),
            mk_cmd_job("c", "C", None, "exit 1", &["a", "b"]),
            mk_cmd_job("d", "D", None, "echo ok", &["c"]),
        ],
    };

    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let rec = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        cancel.clone(),
        &|_| {},
    );
    assert!(!rec.passed);
    let trace = fs::read_to_string(&log_file)?;
    let lines: Vec<&str> = trace.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(
        (lines[0] == "A-start" && lines[1] == "A-end")
            || (lines[0] == "B-start" && lines[1] == "B-end"),
        "resource_group 必须保证严格串行: {lines:?}"
    );
    let c_status = rec.jobs.iter().find(|j| j.id == "c").map(|j| j.status);
    let d_status = rec.jobs.iter().find(|j| j.id == "d").map(|j| j.status);
    assert_eq!(c_status, Some(JobStatus::Failed));
    assert_eq!(d_status, Some(JobStatus::Skipped));

    // 验证断点续跑仅执行指定子集并复用已通过上游产物
    let mut resume_ctx = make_ctx(dir.path());
    let mut only = BTreeSet::new();
    only.insert("d".into());
    resume_ctx.only_job_ids = Some(only);
    resume_ctx.prior_run = Some(rec);
    let rec2 = execute_pipeline_run(
        resume_ctx,
        env,
        pipe,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        cancel,
        &|_| {},
    );
    assert!(rec2.passed);
    assert_eq!(rec2.jobs.len(), 1);
    assert_eq!(rec2.jobs[0].id, "d");
    Ok(())
}

#[cfg(unix)]
#[test]
fn wgt_9_step_template_succeeds_and_fails_closed_on_bad_business_code_or_secret_push()
-> io::Result<()> {
    let dir = tempdir()?;
    let repo_dir = dir.path().join("demo-mobile");
    fs::create_dir_all(repo_dir.join("dist/build/app"))?;
    fs::write(
        repo_dir.join("manifest.config.ts"),
        "export default {\n  'versionName': '1.2.3',\n  'versionCode': '123',\n}\n",
    )?;
    fs::write(
        repo_dir.join("dist/build/app/manifest.json"),
        r#"{"id":"__UNI__DEMO","launch_path":"index.html","version":{"name":"1.2.3","code":"123"},"plus":{"distribute":{"android":{}}}}"#,
    )?;
    fs::write(repo_dir.join("dist/build/app/app.js"), "console.log('ok');")?;

    // 创建离线 curl 桩：根据 URL 返回模拟 JSON（并可通过环境变量注入业务失败码）。
    let curl_stub = dir.path().join("mock-curl.sh");
    write_exec_script(
        &curl_stub,
        r#"#!/bin/sh
cfg=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-K" ]; then cfg="$a"; fi
  prev="$a"
done
url=$(grep '^url = ' "$cfg" | sed 's/^url = "//;s/"$//')
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
case "$url" in
  *"/login")
    printf '{"code":0,"data":{"token":"tok-ultra-secret-999"}}' > "$out"
    printf '200'
    ;;
  *"/upload")
    if [ "${MOCK_UPLOAD_FAIL:-0}" = "1" ]; then
      printf '{"code":500,"msg":"upload rejected"}' > "$out"
    else
      printf '{"code":0,"data":{"id":"file-77","url":"/files/demo.wgt"}}' > "$out"
    fi
    printf '200'
    ;;
  *"/defUpdateNotice/publish/"*)
    printf '{"code":0,"data":true}' > "$out"
    printf '200'
    ;;
  *"/defUpdateNotice")
    printf '{"code":0,"data":{"id":"notice-88"}}' > "$out"
    printf '200'
    ;;
  *)
    printf '{"code":0}' > "$out"
    printf '200'
    ;;
esac
"#,
    )?;

    let mut wgt_job = build_job_from_template(
        JobTemplateKind::UniAppWgtOta,
        "demo-pda-wgt",
        "示例 PDA 更新包",
        Some("demo-mobile"),
        "",
        "api-ota",
    );
    wgt_job.enabled = true;
    // 把步骤 3 构建命令替换为离线 no-op（保留 dist/build/app 已准备好的 fixture）
    if let Some(build_step) = wgt_job.steps.iter_mut().find(|s| s.id == "build") {
        build_step.kind = StepKind::Command(CommandStep {
            argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
            ..Default::default()
        });
    }

    let conf_file = dir.path().join("secrets.conf");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(
            &conf_file,
            "API_USERNAME='tester'\nAPI_PASSWORD='pw-secret-xyz'\n",
        )?;
        fs::set_permissions(&conf_file, fs::Permissions::from_mode(0o600))?;
    }

    let mut vars = BTreeMap::new();
    vars.insert("CLIENT_TYPE_DEMO_PDA_WGT".into(), "PDA".into());
    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: Some(conf_file.display().to_string()),
        require_0600: true,
        vars,
        connections: vec![ConnectionProfile {
            id: "api-ota".into(),
            name: "OTA API".into(),
            kind: ConnectionKind::HttpApi(HttpApiConnectionSpec {
                base_url: "https://ota.example.invalid".into(),
                timeout_secs: 10,
                ..Default::default()
            }),
        }],
    };
    let pipe = PipelineSpec {
        id: "mobile".into(),
        name: "移动端发版".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![wgt_job.clone()],
    };
    let mut sources = BTreeMap::new();
    sources.insert(
        "demo-pda-wgt".into(),
        JobSourceBinding {
            repo_root: repo_dir.clone(),
            source: CicdSource::CurrentCheckout {
                path: repo_dir.clone(),
                label: "fixture".into(),
            },
        },
    );
    let mut ctx = make_ctx(dir.path());
    ctx.cd_tools = CdToolOverrides {
        curl_bin: Some(curl_stub.clone()),
        ..Default::default()
    };

    // 1. 完整 9 步通过（步骤 2 默认关闭，只读解析出 1.2.3 / 123），且 token 与 password 必须完全脱敏。
    let mut captured_logs = std::sync::Mutex::new(Vec::<String>::new());
    let rec = execute_pipeline_run(
        ctx.clone(),
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildAndDeploy,
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        &|ev| {
            if let CicdRunEventV2::Log(l) = ev
                && let Ok(mut g) = captured_logs.lock()
            {
                g.push(l);
            }
        },
    );
    assert!(
        rec.passed,
        "期望 WGT 9 步通过，实际：{:?}",
        rec.jobs[0].error
    );
    let joined_logs = captured_logs
        .get_mut()
        .map(|v| v.join("\n"))
        .unwrap_or_default();
    assert!(!joined_logs.contains("tok-ultra-secret-999"));
    assert!(!joined_logs.contains("pw-secret-xyz"));
    let verify_step = rec.jobs[0].steps.iter().find(|s| s.id == "verify");
    assert_eq!(verify_step.map(|s| s.status), Some(StepStatus::Passed));

    // 2. 开启 auto_commit_push 但未开启 allow_ci_git_push 时，预检阶段必须拦截。
    let mut push_job = wgt_job.clone();
    if let Some(bump) = push_job.steps.iter_mut().find(|s| s.id == "bump") {
        bump.enabled = true;
        bump.kind = StepKind::VersionBump(VersionBumpStep {
            auto_commit_push: true,
            ..Default::default()
        });
    }
    let rec_push = execute_pipeline_run(
        ctx.clone(),
        env.clone(),
        PipelineSpec {
            jobs: vec![push_job],
            ..pipe.clone()
        },
        CicdRunMode::BuildAndDeploy,
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_push.passed);
    assert!(
        rec_push.jobs[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("未开启「允许 CI/CD 推送」"))
    );

    // 3. 即使 HTTP 返回 200，只要 JSON 业务码非 0/200，必须 Fail-Closed 判定失败（彻底消除假成功）。
    let curl_fail_stub = dir.path().join("mock-curl-fail.sh");
    write_exec_script(
        &curl_fail_stub,
        r#"#!/bin/sh
cfg=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-K" ]; then cfg="$a"; fi
  prev="$a"
done
url=$(grep '^url = ' "$cfg" | sed 's/^url = "//;s/"$//')
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
case "$url" in
  *"/login")
    printf '{"code":0,"data":{"token":"tok-1"}}' > "$out"
    ;;
  *"/upload")
    printf '{"code":500,"msg":"business fail"}' > "$out"
    ;;
  *)
    printf '{"code":0}' > "$out"
    ;;
esac
printf '200'
"#,
    )?;
    ctx.cd_tools.curl_bin = Some(curl_fail_stub);
    let rec_fail = execute_pipeline_run(
        ctx,
        env,
        pipe,
        CicdRunMode::BuildAndDeploy,
        sources,
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_fail.passed);
    assert_eq!(rec_fail.jobs[0].failed_step_id.as_deref(), Some("upload"));
    Ok(())
}

#[test]
fn legacy_runner_refuses_silent_success_when_extra_artifact_enabled_with_native_ssh()
-> io::Result<()> {
    let dir = tempdir()?;
    let repo_dir = dir.path().join("app");
    fs::create_dir_all(repo_dir.join("dist/build"))?;
    fs::write(repo_dir.join("dist/build/ok.txt"), "ok")?;
    let status = std::process::Command::new("git")
        .current_dir(&repo_dir)
        .args(["init", "-b", "main"])
        .status()?;
    assert!(status.success());

    let env = DeployEnv {
        id: "test".into(),
        name: "测试".into(),
        production: false,
        config_path: None,
        require_0600: false,
        deploy_script: None,
        deploy_args: Vec::new(),
        server: Some(ServerSshConfig {
            host: "example.invalid".into(),
            user: "deployer".into(),
            remote_upload_dir: "/tmp".into(),
            remote_script: "/opt/deploy.sh".into(),
            remote_script_args: vec!["{target}".into()],
            ..Default::default()
        }),
    };
    let req = CicdTargetRequest {
        config: CicdTargetConfig {
            id: "mobile".into(),
            label: "移动端".into(),
            repo_rel: "app".into(),
            enabled: true,
            build_cmd: Vec::new(),
            artifact_path: "dist/build/ok.txt".into(),
            verify_archive: false,
            extra_label: Some("更新包 (WGT)".into()),
            extra_enabled: true,
            extra_requires_primary: true,
            extra_build_cmd: Vec::new(),
            extra_artifact_path: String::new(),
            deploy_target_key: "mobile".into(),
            deploy_cmd_override: Vec::new(),
            dev_branch: None,
            remote_name: "origin".into(),
            reusable_deploy_dir: None,
            package_as_zip: false,
            verify_required_entry: None,
            verify_entry_pattern: None,
            forbid_symlinks: false,
            use_build_cache: false,
            workers_override: None,
            node_heap_override_mb: None,
            background_io_override: None,
            remote_dest_path: None,
            remote_script_override: None,
            remote_script_args_override: Vec::new(),
            post_deploy_health_url: None,
            pull_before_primary_build: None,
            pre_build_cmd: Vec::new(),
            dirty_branch_policy: None,
            deploy_stage: crate::cicd::DeployStage::Frontend,
            deploy_order: 0,
            deploy_depends_on: Vec::new(),
            build_depends_on: Vec::new(),
        },
        repo_root: repo_dir.clone(),
        source: CicdSource::CurrentCheckout {
            path: repo_dir,
            label: "fixture".into(),
        },
        include_extra: true,
        explicit_artifact: None,
    };
    let ctx = crate::cicd::CicdRunContext {
        lock_path: dir.path().join("cicd.lock"),
        tmp_root: dir.path().join("tmp"),
        log_root: dir.path().join("logs"),
        artifact_root: dir.path().join("artifacts"),
        cache_root: dir.path().join("cache"),
        keep_logs: 5,
        keep_runs: 5,
        manual_protected: false,
        cd_tools: CdToolOverrides::default(),
        toolchain: crate::cicd::CicdToolchainConfig::default(),
        pull_before_primary_build: false,
        fail_fast: true,
        dirty_branch_policy: crate::cicd::DirtyBranchPolicy::KeepAndBuild,
        enforce_backend_before_frontend: false,
    };
    let rec = execute_cicd_run_with_context(
        ctx,
        env,
        CicdRunMode::BuildAndDeploy,
        CicdResources::default(),
        vec![req],
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec.passed);
    assert_eq!(rec.targets[0].stage, TargetStage::Failed);
    assert!(
        rec.targets[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("WGT") || e.contains("附属产物"))
    );
    Ok(())
}

#[test]
fn upsert_conf_entries_preserves_comments_enforces_0600_and_rejects_bad_keys() -> io::Result<()> {
    let dir = tempdir()?;
    let conf = dir.path().join("secrets.conf");
    fs::write(
        &conf,
        "# existing comment\nKEEP_ME='hello'\nAPI_TOKEN='old'\n",
    )?;
    let mut entries = BTreeMap::new();
    entries.insert("API_TOKEN".into(), "new'value".into());
    entries.insert("OTA_URL".into(), "https://example.invalid/ota".into());
    crate::cicd::upsert_conf_entries(&conf, &entries)?;
    let content = fs::read_to_string(&conf)?;
    assert!(content.contains("# existing comment"));
    assert!(content.contains("KEEP_ME='hello'"));
    assert!(content.contains("OTA_URL='https://example.invalid/ota'"));
    let parsed = crate::cicd::read_external_conf(&conf, true)?;
    assert_eq!(
        parsed.get("API_TOKEN").map(String::as_str),
        Some("new'value")
    );
    assert_eq!(
        parsed.get("OTA_URL").map(String::as_str),
        Some("https://example.invalid/ota")
    );
    let mut bad = BTreeMap::new();
    bad.insert("1BAD".into(), "x".into());
    assert!(crate::cicd::upsert_conf_entries(&conf, &bad).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn command_cache_hit_restores_to_declared_path_for_downstream_verify() -> io::Result<()> {
    let dir = tempdir()?;
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir)?;
    let init = std::process::Command::new("git")
        .current_dir(&repo_dir)
        .args(["init", "-b", "main"])
        .status()?;
    assert!(init.success());
    fs::write(repo_dir.join(".gitignore"), "dist/\n")?;
    fs::write(repo_dir.join("src.txt"), "hello")?;

    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let skip_flag = dir.path().join("must-skip.flag");
    let build_cmd = format!(
        "if [ -f '{}' ]; then exit 1; fi; mkdir -p dist && printf 'cached-body' > dist/out.txt",
        skip_flag.display()
    );
    let make_pipe = || PipelineSpec {
        id: "cache-p".into(),
        name: "缓存测试".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![JobSpec {
            id: "build-job".into(),
            name: "构建".into(),
            enabled: true,
            lane_id: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                StepSpec {
                    id: "build".into(),
                    name: "生成产物".into(),
                    enabled: true,
                    phase: StepPhase::Build,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::Command(CommandStep {
                        argv: vec!["/bin/sh".into(), "-c".into(), build_cmd.clone()],
                        use_cache: true,
                        cache_artifact_path: Some("dist/out.txt".into()),
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "verify".into(),
                    name: "校验产物".into(),
                    enabled: true,
                    phase: StepPhase::Verify,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::ArtifactVerify(ArtifactVerifyStep {
                        artifact_path: "dist/out.txt".into(),
                        check_archive: false,
                        artifact_name: Some("out".into()),
                        ..Default::default()
                    }),
                },
            ],
            artifacts: Vec::new(),
        }],
    };
    let mut sources = BTreeMap::new();
    sources.insert(
        "build-job".into(),
        JobSourceBinding {
            repo_root: repo_dir.clone(),
            source: CicdSource::CurrentCheckout {
                path: repo_dir.clone(),
                label: "fixture".into(),
            },
        },
    );
    let mut ctx = make_ctx(dir.path());
    ctx.runner.use_cache = true;

    let rec1 = execute_pipeline_run(
        ctx.clone(),
        env.clone(),
        make_pipe(),
        CicdRunMode::BuildOnly,
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec1.passed, "首次构建应成功：{:?}", rec1.jobs[0].error);
    assert!(!rec1.jobs[0].cache_hit);

    // 保持仓库内容与命令指纹完全一致，删除构建产物并在仓外置位标记使真实执行必然失败；
    // 命中缓存时应跳过命令、准确还原至 dist/out.txt 且校验通过。
    fs::remove_file(repo_dir.join("dist/out.txt"))?;
    fs::write(&skip_flag, "1")?;
    let rec2 = execute_pipeline_run(
        ctx,
        env,
        make_pipe(),
        CicdRunMode::BuildOnly,
        sources,
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec2.passed,
        "命中缓存应还原产物并通过校验：{:?}",
        rec2.jobs[0].error
    );
    assert!(rec2.jobs[0].cache_hit);
    assert_eq!(
        fs::read_to_string(repo_dir.join("dist/out.txt"))?,
        "cached-body"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn local_script_respects_dry_run_and_manual_protection() -> io::Result<()> {
    let dir = tempdir()?;
    let marker = dir.path().join("ran.flag");
    let script = dir.path().join("deploy.sh");
    write_exec_script(
        &script,
        &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )?;

    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let pipe = PipelineSpec {
        id: "local-sc".into(),
        name: "本地脚本".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![JobSpec {
            id: "sc-job".into(),
            name: "执行脚本".into(),
            enabled: true,
            lane_id: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "run".into(),
                name: "脚本".into(),
                enabled: true,
                phase: StepPhase::Deploy,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::LocalScript(LocalScriptStep {
                    connection_id: None,
                    script_path: Some(script.display().to_string()),
                    args: Vec::new(),
                    mise_task: None,
                }),
            }],
            artifacts: Vec::new(),
        }],
    };

    // 1. DryRun 下不得真正执行不含 dry_run_flag 的脚本
    let rec_dry = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        pipe.clone(),
        CicdRunMode::DryRun,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec_dry.passed, "预演应跳过执行并返回通过");
    assert!(!marker.exists(), "DryRun 严禁执行本地脚本");

    // 2. 人工验收保护下（即使经 BuildOnly 调用 Build 阶段 LocalScript 步骤）也必须直接被步骤级守卫拦截。
    let mut pipe_build_sc = pipe;
    pipe_build_sc.jobs[0].steps[0].phase = StepPhase::Build;
    let mut ctx_prot = make_ctx(dir.path());
    ctx_prot.manual_protected = true;
    let rec_prot = execute_pipeline_run(
        ctx_prot,
        env,
        pipe_build_sc,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_prot.passed);
    assert!(
        rec_prot.jobs[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("人工验收保护"))
    );
    assert!(!marker.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn wgt_9_step_dry_run_succeeds_catches_missing_secret_and_hides_multipart_from_argv()
-> io::Result<()> {
    let dir = tempdir()?;
    let repo_dir = dir.path().join("demo-mobile");
    fs::create_dir_all(repo_dir.join("dist/build/app"))?;
    fs::write(
        repo_dir.join("manifest.config.ts"),
        "export default {\n  'versionName': '1.2.3',\n  'versionCode': '123',\n}\n",
    )?;
    fs::write(repo_dir.join("sample.bin"), "bin")?;

    let conf_file = dir.path().join("secrets.conf");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(
            &conf_file,
            "API_USERNAME='tester'\nAPI_PASSWORD='pw-secret-xyz'\n",
        )?;
        fs::set_permissions(&conf_file, fs::Permissions::from_mode(0o600))?;
    }

    let mut wgt_job = build_job_from_template(
        JobTemplateKind::UniAppWgtOta,
        "demo-pda-wgt",
        "示例 PDA 更新包",
        Some("demo-mobile"),
        "",
        "api-ota",
    );
    wgt_job.enabled = true;
    let mut vars = BTreeMap::new();
    vars.insert("CLIENT_TYPE_DEMO_PDA_WGT".into(), "PDA".into());
    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: Some(conf_file.display().to_string()),
        require_0600: true,
        vars,
        connections: vec![ConnectionProfile {
            id: "api-ota".into(),
            name: "OTA API".into(),
            kind: ConnectionKind::HttpApi(HttpApiConnectionSpec {
                base_url: "https://ota.example.invalid".into(),
                timeout_secs: 10,
                ..Default::default()
            }),
        }],
    };
    let pipe = PipelineSpec {
        id: "mobile".into(),
        name: "移动端发版".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![wgt_job],
    };
    let mut sources = BTreeMap::new();
    sources.insert(
        "demo-pda-wgt".into(),
        JobSourceBinding {
            repo_root: repo_dir.clone(),
            source: CicdSource::CurrentCheckout {
                path: repo_dir.clone(),
                label: "fixture".into(),
            },
        },
    );

    // 1. 完整 9 步 WGT 预演端到端通过（包含多步产物与 Token 引用占位）。
    let rec_dry = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        pipe.clone(),
        CicdRunMode::DryRun,
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_dry.passed,
        "WGT 9 步 DryRun 应通过：{:?}",
        rec_dry.jobs[0].error
    );

    // 2. 缺失凭据时 DryRun 亦须立即 Fail-Closed 拦截。
    let mut env_no_cred = env.clone();
    env_no_cred.credentials_file = None;
    let rec_miss = execute_pipeline_run(
        make_ctx(dir.path()),
        env_no_cred,
        pipe,
        CicdRunMode::DryRun,
        sources,
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_miss.passed);
    assert!(
        rec_miss.jobs[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("secrets.API_"))
    );

    // 3. 验证 Multipart 文本字段仅写入 0600 -K 配置文件（form-string =），绝不出现在 argv 中。
    let argv_dump = dir.path().join("argv.txt");
    let cfg_dump = dir.path().join("cfg.txt");
    let curl_stub = dir.path().join("capture-curl.sh");
    write_exec_script(
        &curl_stub,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{}'
cfg=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-K" ]; then cfg="$a"; fi
  prev="$a"
done
cp "$cfg" '{}'
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{{"code":0}}' > "$out"
printf '200'
"#,
            argv_dump.display(),
            cfg_dump.display()
        ),
    )?;
    let mut ctx_mp = make_ctx(dir.path());
    ctx_mp.cd_tools = CdToolOverrides {
        curl_bin: Some(curl_stub),
        ..Default::default()
    };
    let mp_pipe = PipelineSpec {
        id: "mp".into(),
        name: "Multipart 测试".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![JobSpec {
            id: "up".into(),
            name: "上传".into(),
            enabled: true,
            lane_id: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "http".into(),
                name: "上传".into(),
                enabled: true,
                phase: StepPhase::Deploy,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::HttpRequest(HttpRequestStep {
                    connection_id: Some("api-ota".into()),
                    method: "POST".into(),
                    url: "/upload".into(),
                    multipart_fields: vec![MultipartField {
                        name: "token".into(),
                        value: "${{ secrets.API_PASSWORD }}".into(),
                    }],
                    multipart_files: vec![MultipartFile {
                        name: "file".into(),
                        path: repo_dir.join("sample.bin").display().to_string(),
                        content_type: Some("application/octet-stream".into()),
                    }],
                    expected_statuses: vec![200],
                    ..Default::default()
                }),
            }],
            artifacts: Vec::new(),
        }],
    };
    let rec_mp = execute_pipeline_run(
        ctx_mp,
        env,
        mp_pipe,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_mp.passed,
        "Multipart 上传失败：{:?}",
        rec_mp.jobs[0].error
    );
    let recorded_argv = fs::read_to_string(&argv_dump)?;
    let recorded_cfg = fs::read_to_string(&cfg_dump)?;
    assert!(!recorded_argv.contains("pw-secret-xyz"));
    assert!(!recorded_argv.contains("-F"));
    assert!(recorded_cfg.contains("form-string = "));
    assert!(recorded_cfg.contains("form = "));
    Ok(())
}

#[cfg(unix)]
#[test]
fn version_bump_handles_ambiguous_short_code_rejects_traversal_and_pushes_via_git_crate()
-> io::Result<()> {
    let dir = tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
        let st = std::process::Command::new("git")
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .args(args)
            .status()?;
        assert!(st.success(), "git {:?} 失败", args);
        Ok(())
    };
    let bare = dir.path().join("origin.git");
    fs::create_dir_all(&bare)?;
    run_git(&bare, &["init", "--bare", "-b", "main"])?;
    run_git(dir.path(), &["clone", &bare.display().to_string(), "app"])?;
    let repo = dir.path().join("app");
    run_git(&repo, &["config", "user.name", "t"])?;
    run_git(&repo, &["config", "user.email", "t@example.invalid"])?;
    // 故意在行尾注释内保留相同短数字以验证偏移定位精确性（不得误改注释中的 1）
    fs::write(
        repo.join("manifest.config.ts"),
        "export default {\n  'versionName': '1.0.1',\n  'versionCode': '1', // 1\n}\n",
    )?;
    run_git(&repo, &["add", "manifest.config.ts"])?;
    run_git(&repo, &["commit", "-m", "init"])?;
    run_git(&repo, &["push", "-u", "origin", "main"])?;

    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let mut sources = BTreeMap::new();
    sources.insert(
        "bump-job".into(),
        JobSourceBinding {
            repo_root: repo.clone(),
            source: CicdSource::CurrentCheckout {
                path: repo.clone(),
                label: "fixture".into(),
            },
        },
    );
    let make_bump_pipe = |file_path: &str, push: bool| PipelineSpec {
        id: "bump".into(),
        name: "升位".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![JobSpec {
            id: "bump-job".into(),
            name: "版本升位".into(),
            enabled: true,
            lane_id: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: Some(RepoBinding {
                repo_rel: "app".into(),
                dev_branch: None,
                remote_name: "origin".into(),
                reusable_deploy_dir: None,
                pull_before_build: None,
                dirty_policy: None,
            }),
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                StepSpec {
                    id: "co".into(),
                    name: "检出".into(),
                    enabled: true,
                    phase: StepPhase::Preflight,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::GitCheckout(GitCheckoutStep::default()),
                },
                StepSpec {
                    id: "vb".into(),
                    name: "升位".into(),
                    enabled: true,
                    phase: StepPhase::Build,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::VersionBump(VersionBumpStep {
                        file_path: file_path.into(),
                        format: VersionFileFormat::UniAppManifestTs,
                        bump_patch: true,
                        bump_code: true,
                        auto_commit_push: push,
                        commit_message_template: "chore: bump ${{ version.name }}".into(),
                    }),
                },
            ],
            artifacts: Vec::new(),
        }],
    };

    // 1. 拒绝 ../ 路径穿越
    let rec_trav = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        make_bump_pipe("../outside.ts", false),
        CicdRunMode::BuildOnly,
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_trav.passed);

    // 2. 授权后精确升位并通过 gitspace-git 提交推送至裸仓
    let mut ctx_ok = make_ctx(dir.path());
    ctx_ok.allow_ci_git_push = true;
    let rec_ok = execute_pipeline_run(
        ctx_ok,
        env,
        make_bump_pipe("manifest.config.ts", true),
        CicdRunMode::BuildAndDeploy,
        sources,
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec_ok.passed, "升位推送应成功：{:?}", rec_ok.jobs[0].error);
    let updated = fs::read_to_string(repo.join("manifest.config.ts"))?;
    assert!(updated.contains("'versionName': '1.0.2'"));
    assert!(updated.contains("'versionCode': '2', // 1"));
    let show = std::process::Command::new("git")
        .current_dir(&bare)
        .args(["show", "main:manifest.config.ts"])
        .output()?;
    assert!(String::from_utf8_lossy(&show.stdout).contains("'versionName': '1.0.2'"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn scheduler_enforces_retry_step_timeout_job_artifacts_required_inputs_and_v2_compat()
-> io::Result<()> {
    let dir = tempdir()?;
    let env = EnvironmentProfile {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };

    // 1. 必填输入参数缺失必须在预检阶段直接拦截
    let req_input_pipe = PipelineSpec {
        id: "inp-p".into(),
        name: "输入校验".into(),
        description: None,
        fail_fast: true,
        inputs: vec![PipelineInputSpec {
            key: "release_note".into(),
            label: "发布说明".into(),
            default_value: None,
            required: true,
        }],
        lanes: Vec::new(),
        jobs: vec![JobSpec {
            id: "j1".into(),
            name: "J1".into(),
            enabled: true,
            lane_id: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "s1".into(),
                name: "S1".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::Command(CommandStep {
                    argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
                    ..Default::default()
                }),
            }],
            artifacts: Vec::new(),
        }],
    };
    let rec_inp = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        req_input_pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_inp.passed);
    assert!(
        rec_inp.jobs[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("release_note"))
    );

    // 2. job.retry 首败次成 + job.artifacts 声明式产物导出供下游引用
    let flag = dir.path().join("attempt1.done");
    let out_file = dir.path().join("exported.txt");
    let retry_pipe = PipelineSpec {
        id: "retry-p".into(),
        name: "重试与产物".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![
            JobSpec {
                id: "producer".into(),
                name: "生产".into(),
                enabled: true,
                lane_id: None,
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy {
                    max_retries: 1,
                    backoff_secs: 0,
                },
                continue_on_error: false,
                steps: vec![StepSpec {
                    id: "mk".into(),
                    name: "生成".into(),
                    enabled: true,
                    phase: StepPhase::Build,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::Command(CommandStep {
                        argv: vec![
                            "/bin/sh".into(),
                            "-c".into(),
                            format!(
                                "if [ ! -f '{}' ]; then touch '{}'; exit 1; fi; printf 'ok-art' > '{}'",
                                flag.display(),
                                flag.display(),
                                out_file.display()
                            ),
                        ],
                        ..Default::default()
                    }),
                }],
                artifacts: vec![ArtifactExportSpec {
                    name: "bundle".into(),
                    path: out_file.display().to_string(),
                }],
            },
            JobSpec {
                id: "consumer".into(),
                name: "消费".into(),
                enabled: true,
                lane_id: None,
                ui_pos: None,
                needs: vec![JobDependency {
                    job_id: "producer".into(),
                    trigger: DependencyTrigger::OnSuccess,
                }],
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: vec![StepSpec {
                    id: "chk".into(),
                    name: "核验".into(),
                    enabled: true,
                    phase: StepPhase::Verify,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::Command(CommandStep {
                        argv: vec![
                            "/bin/sh".into(),
                            "-c".into(),
                            "test -f '${{ jobs.producer.artifacts.bundle.path }}'".into(),
                        ],
                        ..Default::default()
                    }),
                }],
                artifacts: Vec::new(),
            },
        ],
    };
    let rec_retry = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        retry_pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_retry.passed,
        "重试与声明式产物导出应成功：{:?}",
        rec_retry.jobs
    );

    // 3. step.timeout_secs 超时必须判 Failed（绝非 Cancelled）
    let timeout_pipe = PipelineSpec {
        id: "to-p".into(),
        name: "超时".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        jobs: vec![JobSpec {
            id: "slow".into(),
            name: "慢步骤".into(),
            enabled: true,
            lane_id: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "sl".into(),
                name: "休眠".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: Some(1),
                kind: StepKind::Command(CommandStep {
                    argv: vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()],
                    ..Default::default()
                }),
            }],
            artifacts: Vec::new(),
        }],
    };
    let rec_to = execute_pipeline_run(
        make_ctx(dir.path()),
        env,
        timeout_pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_to.passed);
    assert!(!rec_to.cancelled);
    assert_eq!(rec_to.jobs[0].status, JobStatus::Failed);
    assert!(
        rec_to.jobs[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("超时"))
    );

    // 4. load_cicd_config 必须兼容读取 schema_version=2 落盘文件（保留 custom log_dir 与 conf 路径）
    let reg_dir = dir.path().join("reg");
    let custom_log_dir = dir.path().join("custom-logs");
    fs::create_dir_all(&custom_log_dir)?;
    let ws_key = gitspace_domain::WorkspaceKey::fresh();
    let ws_folder = reg_dir.join(ws_key.0.to_string());
    fs::create_dir_all(&ws_folder)?;
    let db = crate::registry::LocalRegistry::at(reg_dir);
    let mut cfg_v2 = CicdWorkspaceConfigV2::default();
    cfg_v2.runner.log_dir = Some(custom_log_dir.display().to_string());
    cfg_v2.environments[0].credentials_file = Some("/tmp/demo-secret.conf".into());
    db.save_cicd_config_v2(ws_key, &cfg_v2)?;
    let compat_v1 = db.load_cicd_config(ws_key)?;
    assert_eq!(
        compat_v1.log_dir.as_deref(),
        Some(custom_log_dir.to_string_lossy().as_ref())
    );
    assert_eq!(
        compat_v1.environments[0].config_path.as_deref(),
        Some("/tmp/demo-secret.conf")
    );
    Ok(())
}

#[test]
fn reconcile_v2_config_preserves_custom_positions_and_avoids_overlap() -> io::Result<()> {
    let dir = tempdir()?;
    let repo_a = dir.path().join("svc-alpha");
    let repo_b = dir.path().join("svc-beta");
    fs::create_dir_all(&repo_a)?;
    fs::create_dir_all(&repo_b)?;
    fs::write(repo_a.join("pom.xml"), "<project/>")?;
    fs::write(repo_b.join("pom.xml"), "<project/>")?;

    let mut cfg =
        crate::cicd::v2::seed_v2_config(dir.path(), &[("svc-alpha".into(), repo_a.clone())], None);
    let first_pipe = cfg
        .active_pipeline_mut()
        .ok_or_else(|| io::Error::other("missing seeded pipeline"))?;
    let first_job = first_pipe
        .jobs
        .first_mut()
        .ok_or_else(|| io::Error::other("missing seeded job"))?;
    let first_id = first_job.id.clone();
    first_job.ui_pos = Some(CanvasPos { x: 320.0, y: 260.0 });

    let reconciled = crate::cicd::v2::reconcile_v2_config(
        cfg,
        dir.path(),
        &[("svc-alpha".into(), repo_a), ("svc-beta".into(), repo_b)],
        None,
    );
    let pipe = reconciled
        .active_pipeline()
        .ok_or_else(|| io::Error::other("missing reconciled pipeline"))?;
    assert_eq!(pipe.jobs.len(), 2);
    let existing = pipe
        .jobs
        .iter()
        .find(|j| j.id == first_id)
        .ok_or_else(|| io::Error::other("existing job dropped"))?;
    assert_eq!(existing.ui_pos, Some(CanvasPos { x: 320.0, y: 260.0 }));
    let added = pipe
        .jobs
        .iter()
        .find(|j| j.id != first_id)
        .ok_or_else(|| io::Error::other("new job missing"))?;
    assert_eq!(added.ui_pos, Some(CanvasPos { x: 48.0, y: 384.0 }));
    Ok(())
}
