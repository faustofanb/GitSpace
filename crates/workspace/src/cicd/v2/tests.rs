//! `gitspace-workspace::cicd::v2` 离线全链路单元测试：
//! 覆盖 v1→v2 无损迁移、并发调度与 resource_group 互斥锁、快速失败中止、断点续跑、
//! WGT 完整 9 步闭环（正常通过 / 业务码非 0 失败拦截 / manifest 未清洗失败拦截 / 推送未授权拦截 / Token 脱敏）。

use super::{
    CicdRunContextV2, JobSourceBinding, JobTemplateKind, build_job_from_template,
    execute_pipeline_run, migrate_v1_to_v2,
};
use crate::cicd::{
    CdToolOverrides, CicdRunMode, CicdSource, CicdTargetConfig, CicdWorkspaceConfig,
    ServerSshConfig,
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
        review_reference: None,
        runner: RunnerConfig {
            build_jobs: 2,
            ..RunnerConfig::default()
        },
        generated_files_by_repo: BTreeMap::new(),
        other_env_prefixes: Vec::new(),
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
    assert_eq!(v2.runner.deploy_jobs, 4);
    let pipe = &v2.pipelines[0];
    // 方案 C 标准 4 列矩阵：后端(3) + 移动端H5(3) + 移动端WGT(2) = 8 个细粒度并行节点。
    assert_eq!(pipe.stages, default_matrix_stages());
    assert_eq!(pipe.jobs.len(), 8);
    assert!(pipe.jobs.iter().all(|j| j.resource_group.is_none()));
    let compiled = compile_effective_jobs(&pipe.stages, &pipe.jobs);
    let analysis = validate_dag(&compiled);
    assert!(analysis.is_ok());
    assert_eq!(analysis.ok().map(|a| a.waves.len()), Some(4));

    let wgt_build = pipe.jobs.iter().find(|j| j.id == "demo-app-wgt-build");
    let wgt_pub = pipe.jobs.iter().find(|j| j.id == "demo-app-wgt-publish");
    assert_eq!(
        wgt_build.map(|j| (
            j.enabled,
            j.steps.len(),
            j.needs.is_empty(),
            j.stage_id.as_deref()
        )),
        Some((true, 5, true, Some("build")))
    );
    assert_eq!(
        wgt_pub.map(|j| (
            j.enabled,
            j.steps.len(),
            j.stage_id.as_deref(),
            j.needs
                .iter()
                .map(|d| d.job_id.as_str())
                .collect::<Vec<_>>()
        )),
        Some((true, 4, Some("deploy-other"), vec!["demo-app-wgt-build"]))
    );
    let h5_build = pipe.jobs.iter().find(|j| j.id == "demo-app-build");
    let h5_upload = pipe.jobs.iter().find(|j| j.id == "demo-app-upload");
    let h5_deploy = pipe.jobs.iter().find(|j| j.id == "demo-app-deploy");
    assert!(h5_build.is_some_and(|j| j.needs.is_empty() && j.stage_id.as_deref() == Some("build")));
    assert!(h5_upload.is_some_and(|j| {
        j.stage_id.as_deref() == Some("upload")
            && j.needs
                .iter()
                .map(|d| d.job_id.as_str())
                .collect::<Vec<_>>()
                == vec!["demo-app-build"]
    }));
    assert!(h5_deploy.is_some_and(|j| {
        j.stage_id.as_deref() == Some("deploy-other")
            && j.needs
                .iter()
                .map(|d| d.job_id.as_str())
                .collect::<Vec<_>>()
                == vec!["demo-app-upload"]
    }));

    // 编译后的等效栅栏 DAG：后端部署等待前两列汇聚点，其他端部署与 WGT 发布等待后端部署。
    let api_dep_eff: BTreeSet<&str> = compiled
        .iter()
        .find(|j| j.id == "demo-api-deploy")
        .map(|j| j.needs.iter().map(|d| d.job_id.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        api_dep_eff,
        ["demo-api-upload", "demo-app-upload", "demo-app-wgt-build"]
            .into_iter()
            .collect()
    );
    let app_dep_eff: BTreeSet<&str> = compiled
        .iter()
        .find(|j| j.id == "demo-app-deploy")
        .map(|j| j.needs.iter().map(|d| d.job_id.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        app_dep_eff,
        ["demo-app-upload", "demo-api-deploy"].into_iter().collect()
    );
    let wgt_pub_eff: BTreeSet<&str> = compiled
        .iter()
        .find(|j| j.id == "demo-app-wgt-publish")
        .map(|j| j.needs.iter().map(|d| d.job_id.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        wgt_pub_eff,
        ["demo-app-wgt-build", "demo-api-deploy"]
            .into_iter()
            .collect()
    );

    // 显式关闭后端优先时，`deploy-other` 阶段列应自动设为流式。
    v1.enforce_backend_before_frontend = false;
    let v2_flow = migrate_v1_to_v2(&v1);
    assert!(
        v2_flow.pipelines[0]
            .stages
            .iter()
            .any(|s| s.id == "deploy-other" && !s.barrier)
    );
}

/// 外部生成新版本时不读取旧路径替代物，也不写回 manifest。
#[test]
fn delivery_regression_external_version() -> io::Result<()> {
    let d = tempdir()?;
    let file = d.path().join("version.json");
    let mut p = CicdWorkspaceConfigV2::default().pipelines.remove(0);
    let mut job = build_job_from_template(
        JobTemplateKind::RemoteSshDeploy,
        "build",
        "sample",
        None,
        "ssh",
        "",
    );
    job.steps[0].kind = StepKind::VersionBump(VersionBumpStep {
        file_path: "version.json".into(),
        format: VersionFileFormat::JsonManifest,
        ..Default::default()
    });
    p.jobs.push(job);
    let history = RunRecordV2 {
        jobs: vec![JobRunRecord {
            id: "build".into(),
            status: JobStatus::Passed,
            outputs_public: BTreeMap::from([
                ("version_name".into(), "1.2.3".into()),
                ("version_code".into(), "3".into()),
            ]),
            ..Default::default()
        }],
        ..Default::default()
    };
    let sources = BTreeMap::from([(
        "build".into(),
        JobSourceBinding {
            repo_root: d.path().to_path_buf(),
            source: CicdSource::CurrentCheckout {
                path: d.path().to_owned(),
                label: "test".into(),
            },
        },
    )]);
    fs::write(&file, r#"{"versionName":"1.2.3","versionCode":3}"#)?;
    assert!(super::check_local_versions(&p, &history, &sources).is_empty());
    let new = r#"{"versionName":"1.2.4","versionCode":4}"#;
    fs::write(&file, new)?;
    let conflicts = super::check_local_versions(&p, &history, &sources);
    assert!(conflicts.iter().any(|s| s.contains("1.2.3 → 1.2.4")));
    assert_eq!(fs::read_to_string(file)?, new);
    Ok(())
}

/// 同一路径替换、后续运行与复用来源覆盖。
#[test]
fn delivery_regression_lineage_and_replaced_artifact() -> io::Result<()> {
    let d = tempdir()?;
    let path = d.path().join("artifact");
    fs::write(&path, b"one")?;
    let art = ArtifactRecord {
        name: "a".into(),
        path: path.display().to_string(),
        bytes: 3,
        sha256: Some(crate::cicd::archive::file_sha256(&path)?),
        ..Default::default()
    };
    super::verify_history_artifact(&art)?;
    fs::write(&path, b"two")?;
    assert!(super::verify_history_artifact(&art).is_err());
    let mut job = build_job_from_template(
        JobTemplateKind::RemoteSshDeploy,
        "node",
        "release",
        None,
        "ssh",
        "",
    );
    job.enabled = true;
    let mut cfg = CicdWorkspaceConfigV2::default();
    let pipe = &mut cfg.pipelines[0];
    pipe.jobs.push(job);
    let mut history = RunRecordV2 {
        pipeline_id: pipe.id.clone(),
        run_id: "old".into(),
        env_id: "test".into(),
        origin: RunOrigin {
            fingerprint: Some("first".into()),
            reused: vec![JobRunRecord {
                id: "build".into(),
                status: JobStatus::Passed,
                artifacts: vec![art],
                ..Default::default()
            }],
            ..Default::default()
        },
        jobs: vec![JobRunRecord {
            id: "node".into(),
            status: JobStatus::Skipped,
            ..Default::default()
        }],
        ..Default::default()
    };
    let newer = RunRecordV2 {
        run_id: "new".into(),
        env_id: "test".into(),
        jobs: vec![JobRunRecord {
            id: "build".into(),
            status: JobStatus::Passed,
            outputs_public: BTreeMap::from([("version_name".into(), "2.0.0".into())]),
            ..Default::default()
        }],
        ..Default::default()
    };
    let plan = recovery_plan(pipe, &history, &[newer, history.clone()]);
    assert!(plan.blocked.iter().any(|v| v.contains("2.0.0")));
    assert_eq!(plan.reuse, vec!["build"]);
    history.jobs[0].id = "build".into();
    assert_eq!(history.successful_jobs().count(), 0);
    Ok(())
}

/// 使用同一模板在一个作业内插入两次，升级保留本地修改。
#[test]
fn delivery_regression_composition() -> Result<(), String> {
    let mut cfg = CicdWorkspaceConfigV2::default();
    let mut job = build_job_from_template(
        JobTemplateKind::RemoteSshDeploy,
        "node",
        "release",
        None,
        "ssh",
        "",
    );
    job.steps[0].id = "send".into();
    cfg.pipelines[0].jobs.push(job);
    let apply = |c: &CicdWorkspaceConfigV2, text: &str| {
        composition::preview(c, "main", "node", text).map(|p| p.0)
    };
    let capture = r#"{"template":"t","action":"capture","steps":["send"]}"#;
    let a = apply(&cfg, capture)?;
    let b = apply(
        &a,
        r#"{"template":"t","action":"attach","scope":"a","target":"one"}"#,
    )?;
    let mut c = apply(
        &b,
        r#"{"template":"t","action":"attach","scope":"b","target":"two"}"#,
    )?;
    let steps = &mut c.pipelines[0].jobs[0].steps;
    assert_eq!(steps[1].id, "a_send");
    assert_eq!(steps[2].id, "b_send");
    steps[1].name = "local".into();
    steps[0].timeout_secs = Some(300);
    let d = apply(&c, capture)?;
    let next = apply(&d, r#"{"template":"t","action":"upgrade","scope":"a"}"#)?;
    let steps = &next.pipelines[0].jobs[0].steps;
    assert_eq!(steps[1].name, "local");
    assert_eq!(steps[1].timeout_secs, Some(300));
    assert_ne!(steps[2].timeout_secs, Some(300));
    Ok(())
}

#[test]
fn scheduler_enforces_resource_group_and_fail_fast_and_resume() -> io::Result<()> {
    let dir = tempdir()?;
    let log_file = dir.path().join("order.log");
    let mk_cmd_job = |id: &str, name: &str, grp: Option<&str>, cmd: &str, needs: &[&str]| JobSpec {
        id: id.into(),
        name: name.into(),
        enabled: true,
        stage_id: None,
        lane_id: None,
        group_key: None,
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
        stages: Vec::new(),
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
        secret_bindings: BTreeMap::new(),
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
        secret_bindings: BTreeMap::new(),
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
        stages: Vec::new(),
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
fn toolchain_v1_v2_roundtrip_and_mise_bin_override() -> io::Result<()> {
    let dir = tempdir()?;
    let fake_mise = dir.path().join("custom-mise");
    write_exec_script(&fake_mise, "#!/bin/sh\necho '{\"PATH\":\"/custom/bin\"}'\n")?;
    let mut env_ov = BTreeMap::new();
    env_ov.insert("JAVA_HOME".into(), "/custom/jdk".into());
    let v1_tc = crate::cicd::CicdToolchainConfig {
        inherit_login_shell_env: false,
        mise_bin_override: Some(fake_mise.display().to_string()),
        use_mise: true,
        extra_path_dirs: vec!["/extra/bin".into()],
        env_overrides: env_ov.clone(),
    };
    let v1_cfg = CicdWorkspaceConfig {
        toolchain: v1_tc.clone(),
        ..Default::default()
    };
    let v2_cfg = migrate_v1_to_v2(&v1_cfg);
    assert_eq!(
        v2_cfg.runner.toolchain.mise_bin_override,
        v1_tc.mise_bin_override
    );
    assert_eq!(v2_cfg.runner.toolchain.env_overrides, env_ov);
    let back = super::migrate::toolchain_v2_to_v1(&v2_cfg.runner.toolchain);
    assert_eq!(back, v1_tc);
    let status = crate::cicd::detect_toolchains(&back, dir.path());
    assert_eq!(status.mise_path, Some(fake_mise));
    let (_, env_map) = crate::cicd::build_effective_toolchain_env_for_dir(&back, &[], None);
    assert_eq!(
        env_map.get("JAVA_HOME").map(String::as_str),
        Some("/custom/jdk")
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
        secret_bindings: BTreeMap::new(),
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
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "build-job".into(),
            name: "构建".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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
        secret_bindings: BTreeMap::new(),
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
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "sc-job".into(),
            name: "执行脚本".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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
        secret_bindings: BTreeMap::new(),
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
        stages: Vec::new(),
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
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "up".into(),
            name: "上传".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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
    run_git(&bare, &["config", "http.receivepack", "true"])?;
    let _srv = crate::cicd::tests::LoopbackGitHttp::start(dir.path())?;
    run_git(dir.path(), &["clone", &_srv.url("origin.git"), "app"])?;
    let repo = dir.path().join("app");
    run_git(&repo, &["checkout", "-B", "main"])?;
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
        secret_bindings: BTreeMap::new(),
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
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "bump-job".into(),
            name: "版本升位".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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
        secret_bindings: BTreeMap::new(),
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
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "j1".into(),
            name: "J1".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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
        stages: Vec::new(),
        jobs: vec![
            JobSpec {
                id: "producer".into(),
                name: "生产".into(),
                enabled: true,
                stage_id: None,
                lane_id: None,
                group_key: None,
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
                stage_id: None,
                lane_id: None,
                group_key: None,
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
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "slow".into(),
            name: "慢步骤".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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

#[cfg(unix)]
#[test]
fn scheduler_runs_builds_uploads_parallel_then_backend_deploy_then_parallel_frontend_deploys()
-> io::Result<()> {
    let dir = tempdir()?;
    let mk_deploy_script = |name: &str, body: &str| -> io::Result<String> {
        let p = dir.path().join(name);
        write_exec_script(&p, &format!("#!/bin/sh\nset -e\n{body}\n"))?;
        Ok(p.display().to_string())
    };
    let be_started = dir.path().join("be_deploy.started");
    let be_done = dir.path().join("be_deploy.done");
    let fe1_overlap = dir.path().join("fe1_overlap.ok");
    let fe1_started = dir.path().join("fe1_deploy.started");
    let fe2_started = dir.path().join("fe2_deploy.started");

    // 后端部署启动后，等待慢前端 fe1-build 写入 fe1_overlap 屏障，证明“后端部署与前端构建真实并行”。
    let be_deploy_sc = mk_deploy_script(
        "be_deploy.sh",
        &format!(
            "touch '{}'\ni=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done\ntest -f '{}'\ntouch '{}'",
            be_started.display(),
            fe1_overlap.display(),
            fe1_overlap.display(),
            be_done.display(),
        ),
    )?;
    // 前端 1/2 部署均断言后端部署已完成，并互等 started 屏障，证明“后端完成后多前端并行部署”。
    let fe1_deploy_sc = mk_deploy_script(
        "fe1_deploy.sh",
        &format!(
            "test -f '{}'\ntouch '{}'\ni=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done\ntest -f '{}'",
            be_done.display(),
            fe1_started.display(),
            fe2_started.display(),
            fe2_started.display(),
        ),
    )?;
    let fe2_deploy_sc = mk_deploy_script(
        "fe2_deploy.sh",
        &format!(
            "test -f '{}'\ntouch '{}'\ni=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done\ntest -f '{}'",
            be_done.display(),
            fe2_started.display(),
            fe1_started.display(),
            fe1_started.display(),
        ),
    )?;

    let mk_build_job = |id: &str, group: &str, cmd: &str| JobSpec {
        id: id.into(),
        name: id.into(),
        enabled: true,
        stage_id: None,
        lane_id: Some("build".into()),
        group_key: Some(group.into()),
        ui_pos: None,
        needs: Vec::new(),
        repo_binding: None,
        resource_group: None,
        condition: None,
        timeout_secs: Some(10),
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![StepSpec {
            id: "build".into(),
            name: "构建".into(),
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
    let mk_deploy_job = |id: &str, group: &str, script: String, needs: &[&str]| JobSpec {
        id: id.into(),
        name: id.into(),
        enabled: true,
        stage_id: None,
        lane_id: Some("deploy-frontend".into()),
        group_key: Some(group.into()),
        ui_pos: None,
        needs: needs
            .iter()
            .map(|n| JobDependency {
                job_id: (*n).into(),
                trigger: DependencyTrigger::OnSuccess,
            })
            .collect(),
        repo_binding: None,
        resource_group: None,
        condition: None,
        timeout_secs: Some(10),
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![StepSpec {
            id: "deploy".into(),
            name: "部署".into(),
            enabled: true,
            phase: StepPhase::Deploy,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::LocalScript(LocalScriptStep {
                connection_id: None,
                script_path: Some(script),
                args: Vec::new(),
                mise_task: None,
            }),
        }],
        artifacts: Vec::new(),
    };

    let pipe = PipelineSpec {
        id: "fine-dag".into(),
        name: "细粒度并行".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![
            mk_build_job("be-build", "be", "true"),
            mk_build_job(
                "fe1-build",
                "fe1",
                &format!(
                    "i=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done; test -f '{}'; touch '{}'",
                    be_started.display(),
                    be_started.display(),
                    fe1_overlap.display()
                ),
            ),
            mk_build_job("fe2-build", "fe2", "true"),
            mk_deploy_job("be-deploy", "be", be_deploy_sc, &["be-build"]),
            mk_deploy_job(
                "fe1-deploy",
                "fe1",
                fe1_deploy_sc,
                &["fe1-build", "be-deploy"],
            ),
            mk_deploy_job(
                "fe2-deploy",
                "fe2",
                fe2_deploy_sc,
                &["fe2-build", "be-deploy"],
            ),
        ],
    };
    let env = EnvironmentProfile {
        secret_bindings: BTreeMap::new(),
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let mut ctx = make_ctx(dir.path());
    ctx.runner.build_jobs = 2;
    ctx.runner.upload_jobs = 2;
    ctx.runner.deploy_jobs = 4;

    let rec = execute_pipeline_run(
        ctx,
        env,
        pipe,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec.passed, "细粒度并行 DAG 应全部通过：{:?}", rec.jobs);
    assert!(fe1_overlap.exists());
    assert!(be_done.exists());
    assert!(fe1_started.exists());
    assert!(fe2_started.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn scheduler_enforces_independent_build_upload_deploy_semaphores() -> io::Result<()> {
    let dir = tempdir()?;
    let build_trace = dir.path().join("builds.log");
    let d1_flag = dir.path().join("d1.started");
    let d2_flag = dir.path().join("d2.started");

    let d1_sc = dir.path().join("d1.sh");
    let d2_sc = dir.path().join("d2.sh");
    write_exec_script(
        &d1_sc,
        &format!(
            "#!/bin/sh\ntouch '{}'\ni=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done\ntest -f '{}'\n",
            d1_flag.display(),
            d2_flag.display(),
            d2_flag.display()
        ),
    )?;
    write_exec_script(
        &d2_sc,
        &format!(
            "#!/bin/sh\ntouch '{}'\ni=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done\ntest -f '{}'\n",
            d2_flag.display(),
            d1_flag.display(),
            d1_flag.display()
        ),
    )?;

    let mk_b = |id: &str| JobSpec {
        id: id.into(),
        name: id.into(),
        enabled: true,
        stage_id: None,
        lane_id: None,
        group_key: None,
        ui_pos: None,
        needs: Vec::new(),
        repo_binding: None,
        resource_group: None,
        condition: None,
        timeout_secs: Some(10),
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![StepSpec {
            id: "b".into(),
            name: "构建".into(),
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
                        "echo {id}-start >> '{}' && sleep 0.06 && echo {id}-end >> '{}'",
                        build_trace.display(),
                        build_trace.display()
                    ),
                ],
                ..Default::default()
            }),
        }],
        artifacts: Vec::new(),
    };
    let mk_d = |id: &str, sc: &Path| JobSpec {
        id: id.into(),
        name: id.into(),
        enabled: true,
        stage_id: None,
        lane_id: None,
        group_key: None,
        ui_pos: None,
        needs: Vec::new(),
        repo_binding: None,
        resource_group: None,
        condition: None,
        timeout_secs: Some(10),
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![StepSpec {
            id: "d".into(),
            name: "部署".into(),
            enabled: true,
            phase: StepPhase::Deploy,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::LocalScript(LocalScriptStep {
                connection_id: None,
                script_path: Some(sc.display().to_string()),
                args: Vec::new(),
                mise_task: None,
            }),
        }],
        artifacts: Vec::new(),
    };

    let pipe = PipelineSpec {
        id: "pools".into(),
        name: "三池隔离".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![
            mk_b("b1"),
            mk_b("b2"),
            mk_d("d1", &d1_sc),
            mk_d("d2", &d2_sc),
        ],
    };
    let env = EnvironmentProfile {
        secret_bindings: BTreeMap::new(),
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let mut ctx = make_ctx(dir.path());
    ctx.runner.build_jobs = 1;
    ctx.runner.upload_jobs = 2;
    ctx.runner.deploy_jobs = 2;

    let rec = execute_pipeline_run(
        ctx,
        env,
        pipe,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec.passed, "部署池与构建池应彼此独立并发：{:?}", rec.jobs);
    let trace = fs::read_to_string(&build_trace)?;
    let lines: Vec<&str> = trace.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(
        (lines[0] == "b1-start" && lines[1] == "b1-end")
            || (lines[0] == "b2-start" && lines[1] == "b2-end"),
        "build_jobs=1 必须严格串行构建步骤：{lines:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn scheduler_resume_reuploads_fallback_local_artifact_and_build_only_skips_deploy_jobs()
-> io::Result<()> {
    resume_fixture(None)
}

/// 同一隔离传输夹具跑完调度、落盘、健康、策略阻断、跨轮局部恢复和下游栅栏。
#[cfg(unix)]
#[test]
fn delivery_regression_barrier_and_partial_recovery() -> io::Result<()> {
    for expected in [
        DeliveryVerdict::Warning,
        DeliveryVerdict::CleanupBlocked,
        DeliveryVerdict::HealthFailed,
        DeliveryVerdict::Unknown,
    ] {
        resume_fixture(Some(expected))?;
    }
    Ok(())
}

/// 不创建网络连接，真实 Shell 只操作每次新建的临时目录。
#[cfg(unix)]
fn resume_fixture(scenario: Option<DeliveryVerdict>) -> io::Result<()> {
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let art_file = dir.path().join("app.jar");
    fs::write(&art_file, "fake-jar-bytes")?;

    let scp_log = dir.path().join("scp.log");
    let ssh_log = dir.path().join("ssh.log");
    let scp_stub = dir.path().join("mock-scp.sh");
    let ssh_stub = dir.path().join("mock-ssh.sh");
    // 本地无网协议边界执行实际远端命令，禁止用退出码 0 冒充可信完成回执。
    let install = dir.path().join("deploy.sh");
    write_exec_script(&install, "#!/bin/sh\ntest -f \"$2\"\n")?;
    write_exec_script(
        &scp_stub,
        &format!(
            r#"#!/bin/sh
echo "$@" >> '{}'
for dst do :; done
path=${{dst#*:}}
case "$path" in '{}/gitspace-'*) cp '{}' "$path" ;; *) exit 90 ;; esac
"#,
            scp_log.display(),
            dir.path().display(),
            art_file.display()
        ),
    )?;
    write_exec_script(
        &ssh_stub,
        &format!(
            r#"#!/bin/sh
echo "$@" >> '{}'
for cmd do :; done
exec /bin/sh -c "$cmd"
"#,
            ssh_log.display()
        ),
    )?;

    let env = EnvironmentProfile {
        secret_bindings: BTreeMap::new(),
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: vec![ConnectionProfile {
            id: "ssh-default".into(),
            name: "测试主机".into(),
            kind: ConnectionKind::SshHost(Box::new(SshConnectionSpec {
                host: "example.invalid".into(),
                user: "deployer".into(),
                auth_mode: SshAuthModeV2::Key,
                remote_app_dir: dir.path().display().to_string(),
                remote_upload_dir: dir.path().display().to_string(),
                remote_script: install.display().to_string(),
                remote_script_args: vec!["{target}".into(), "{remote_staged}".into()],
                ..Default::default()
            })),
        }],
    };
    let pipe = PipelineSpec {
        id: "resume-p".into(),
        name: "续跑补传".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: default_matrix_stages(),
        jobs: vec![
            JobSpec {
                id: "app-build".into(),
                name: "应用 · 构建".into(),
                enabled: true,
                stage_id: Some("build".into()),
                lane_id: Some("build".into()),
                group_key: Some("app".into()),
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: vec![StepSpec {
                    id: "build".into(),
                    name: "构建".into(),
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
                artifacts: vec![ArtifactExportSpec {
                    name: "primary".into(),
                    path: art_file.display().to_string(),
                }],
            },
            JobSpec {
                id: "app-upload".into(),
                name: "应用 · 上传".into(),
                enabled: true,
                stage_id: Some("upload".into()),
                lane_id: Some("upload".into()),
                group_key: Some("app".into()),
                ui_pos: None,
                needs: vec![JobDependency {
                    job_id: "app-build".into(),
                    trigger: DependencyTrigger::OnSuccess,
                }],
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: vec![StepSpec {
                    id: "upload".into(),
                    name: "SSH 上传".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::SshUpload(SshUploadStep {
                        connection_id: "ssh-default".into(),
                        local_path: "${{ jobs.app-build.artifacts.primary.path }}".into(),
                        remote_staging_name: None,
                    }),
                }],
                artifacts: Vec::new(),
            },
            JobSpec {
                id: "app-deploy".into(),
                name: "应用 · 远端部署".into(),
                enabled: true,
                stage_id: Some("deploy-backend".into()),
                lane_id: Some("deploy-backend".into()),
                group_key: Some("app".into()),
                ui_pos: None,
                needs: vec![JobDependency {
                    job_id: "app-upload".into(),
                    trigger: DependencyTrigger::OnSuccess,
                }],
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: vec![StepSpec {
                    id: "deploy".into(),
                    name: "远端部署".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::SshExec(SshExecStep {
                        delivery: Default::default(),
                        connection_id: "ssh-default".into(),
                        target_key: "app".into(),
                        remote_staged_path: "${{ jobs.app-upload.outputs.remote_staged }}".into(),
                        remote_dest_path: None,
                        remote_script_override: None,
                        remote_script_args: Vec::new(),
                        fallback_local_path: Some(art_file.display().to_string()),
                        post_deploy_health_url: None,
                    }),
                }],
                artifacts: Vec::new(),
            },
        ],
    };

    // 1. BuildOnly 模式下，3 段式里的上传与纯部署节点均应被跳过且整次运行仍为 passed。
    let rec_build = execute_pipeline_run(
        make_ctx(dir.path()),
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec_build.passed, "BuildOnly 应通过：{:?}", rec_build.jobs);
    assert_eq!(
        rec_build
            .jobs
            .iter()
            .find(|j| j.id == "app-upload")
            .map(|j| j.status),
        Some(JobStatus::Skipped)
    );
    assert_eq!(
        rec_build
            .jobs
            .iter()
            .find(|j| j.id == "app-deploy")
            .map(|j| j.status),
        Some(JobStatus::Skipped)
    );

    // 2. 断点续跑仅执行 app-deploy：检测到历史暂存路径失效后自动补传，并经 2 跳从 app-build 继承元数据。
    let mut build_out = BTreeMap::new();
    build_out.insert("git_branch".into(), "develop".into());
    build_out.insert("git_commit".into(), "deadbeef".into());
    build_out.insert("repo_rel".into(), "demo-app".into());
    let mut upload_out = BTreeMap::new();
    upload_out.insert(
        "remote_staged".into(),
        "/tmp/stale-from-prev-run.jar".into(),
    );
    let mut prior = RunRecordV2 {
        run_id: "prior".into(),
        pipeline_id: pipe.id.clone(),
        env_id: env.id.clone(),
        mode_key: "build_and_deploy".into(),
        origin: RunOrigin {
            fingerprint: Some(super::execution_fingerprint(&pipe, &env, &BTreeMap::new())),
            ..Default::default()
        },
        jobs: vec![
            JobRunRecord {
                id: "app-build".into(),
                status: JobStatus::Passed,
                outputs_public: build_out,
                artifacts: vec![ArtifactRecord {
                    name: "primary".into(),
                    path: art_file.display().to_string(),
                    bytes: art_file.metadata()?.len(),
                    size_kb: 1,
                    sha256: Some(crate::cicd::archive::file_sha256(&art_file)?),
                    md5: None,
                }],
                ..Default::default()
            },
            JobRunRecord {
                id: "app-upload".into(),
                status: JobStatus::Passed,
                outputs_public: upload_out,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    if let Some(expected) = scenario {
        let mut pipe = pipe;
        let mut env = env;
        let count = dir.path().join("script-calls");
        let curl = dir.path().join("health");
        let fail = dir.path().join("injected");
        fs::write(&fail, "1")?;
        write_exec_script(
            &install,
            &format!(
                "#!/bin/sh\ntest -f \"$2\" || exit 76\necho called >> '{}'\n",
                count.display()
            ),
        )?;
        write_exec_script(
            &curl,
            if expected == DeliveryVerdict::HealthFailed {
                "#!/bin/sh\necho 503\n"
            } else {
                "#!/bin/sh\necho 200\n"
            },
        )?;
        if let ConnectionKind::SshHost(h) = &mut env.connections[0].kind {
            h.health_timeout_secs = 1;
        }
        let mut down = pipe.jobs[0].clone();
        down.id = "down".into();
        down.stage_id = Some("deploy-other".into());
        down.needs = vec![JobDependency {
            job_id: "app-deploy".into(),
            trigger: DependencyTrigger::OnSuccess,
        }];
        down.steps[0].phase = StepPhase::Deploy;
        down.artifacts.clear();
        pipe.jobs.push(down);
        let deploy = &mut pipe.jobs[2];
        deploy.retry.max_retries = 2;
        deploy.continue_on_error = true;
        deploy.steps[0].continue_on_error = true;
        if let StepKind::SshExec(s) = &mut deploy.steps[0].kind {
            s.post_deploy_health_url = Some("https://isolated.invalid/health".into());
            s.remote_dest_path = Some(dir.path().join("installed").display().to_string());
            s.delivery.require_cleanup = expected == DeliveryVerdict::CleanupBlocked;
        }
        let failure=match expected {
            DeliveryVerdict::HealthFailed=>"".to_owned(),
            DeliveryVerdict::Unknown=>"case \"$cmd\" in *GS_RECEIPT_*) (eval \"$cmd\") | sed '/ start script /,$ { / start script /!d; }' ; exit 255 ;; esac".to_owned(),
            _=>format!("rm() {{ if test -e '{}'; then echo 'Permission denied' >&2; return 1; fi; command rm \"$@\"; }}",fail.display()),
        };
        write_exec_script(
            &ssh_stub,
            &format!(
                r#"#!/bin/sh
for cmd do :; done
if ! command -v sha256sum >/dev/null; then
 sha256sum() {{ shasum -a 256; }}
fi
{failure}
eval "$cmd"
"#
            ),
        )?;
        let run = |base: RunRecordV2| {
            let mut cx = make_ctx(dir.path());
            cx.only_job_ids = Some(
                ["app-deploy".to_owned(), "down".to_owned()]
                    .into_iter()
                    .collect(),
            );
            cx.prior_run = Some(base);
            cx.cd_tools = CdToolOverrides {
                ssh_bin: Some(ssh_stub.clone()),
                scp_bin: Some(scp_stub.clone()),
                curl_bin: Some(curl.clone()),
                ..Default::default()
            };
            execute_pipeline_run(
                cx,
                env.clone(),
                pipe.clone(),
                CicdRunMode::BuildAndDeploy,
                BTreeMap::new(),
                Arc::default(),
                &|_| {},
            )
        };
        prior.origin.fingerprint =
            Some(super::execution_fingerprint(&pipe, &env, &BTreeMap::new()));
        let first = run(prior);
        let receipt = first.jobs[0].steps[0]
            .delivery
            .as_ref()
            .ok_or_else(|| io::Error::other(format!("首次交付无回执 {:?}", first.jobs)))?;
        assert_eq!(receipt.verdict(), expected, "{receipt:?}");
        assert_eq!(first.passed, expected == DeliveryVerdict::Warning);
        assert_eq!(first.jobs[1].status == JobStatus::Passed, first.passed);
        let plan = recovery_plan(&pipe, &first, std::slice::from_ref(&first));
        if expected == DeliveryVerdict::Unknown {
            assert_eq!(plan.manual, vec!["app-deploy"]);
            assert!(!run(first.clone()).passed);
            let mut cx = make_ctx(dir.path());
            cx.prior_run = Some(first);
            cx.review_reference = Some("TEST-41".into());
            cx.only_job_ids = Some(["down".to_owned()].into_iter().collect());
            cx.cd_tools = CdToolOverrides {
                ssh_bin: Some(ssh_stub.clone()),
                scp_bin: Some(scp_stub.clone()),
                curl_bin: Some(curl.clone()),
                ..Default::default()
            };
            let verified = execute_pipeline_run(
                cx,
                env.clone(),
                pipe.clone(),
                CicdRunMode::BuildAndDeploy,
                BTreeMap::new(),
                Arc::default(),
                &|_| {},
            );
            assert!(verified.passed, "{:?}", verified.jobs);
            assert_eq!(verified.origin.reviewed.len(), 1);
            assert!(!verified.origin.review_required);
        } else if first.passed {
            assert!(plan.execute.is_empty());
            assert_eq!(receipt.health_passed, Some(true));
            assert!(receipt.consumed);
        } else {
            assert!(plan.blocked.is_empty(), "{plan:?}");
            assert_eq!(plan.verify.len(), 1);
            fs::remove_file(&fail)?;
            write_exec_script(&curl, "#!/bin/sh\necho 200\n")?;
            let second = run(first);
            assert!(second.passed, "{:?}", second.jobs);
            assert_eq!(second.jobs[1].status, JobStatus::Passed);
            assert_eq!(second.origin.root.as_deref(), Some("prior"));
        }
        assert_eq!(fs::read_to_string(count)?, "called\n");
        assert_eq!(fs::read_to_string(scp_log)?.lines().count(), 1);
        return Ok(());
    }
    let mut ctx_resume = make_ctx(dir.path());
    ctx_resume.only_job_ids = Some(["app-deploy".to_owned()].into_iter().collect());
    ctx_resume.prior_run = Some(prior.clone());
    ctx_resume.cd_tools = CdToolOverrides {
        ssh_bin: Some(ssh_stub.clone()),
        scp_bin: Some(scp_stub.clone()),
        ..Default::default()
    };
    let rec_resume = execute_pipeline_run(
        ctx_resume,
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_resume.passed,
        "续跑补传并部署应通过：{:?}",
        rec_resume.jobs[0].error
    );
    assert_eq!(rec_resume.jobs[0].branch, "develop");
    assert_eq!(rec_resume.jobs[0].commit_oid, "deadbeef");
    let scp_called = fs::read_to_string(&scp_log)?;
    assert!(scp_called.contains(&art_file.display().to_string()));
    assert!(scp_called.contains("-reupload.jar"));
    let ssh_called = fs::read_to_string(&ssh_log)?;
    assert!(ssh_called.contains("-reupload.jar"));
    assert!(!ssh_called.contains("stale-from-prev-run.jar"));

    // 3. 无 group_key 的 3 段式引用链（deploy 仅引 upload，upload 引 build）续跑时也能跨 2 跳继承元数据。
    let mut ungrouped_pipe = pipe;
    for j in &mut ungrouped_pipe.jobs {
        j.group_key = None;
    }
    let mut ctx_ug = make_ctx(dir.path());
    ctx_ug.only_job_ids = Some(["app-deploy".to_owned()].into_iter().collect());
    prior.origin.fingerprint = Some(super::execution_fingerprint(
        &ungrouped_pipe,
        &env,
        &BTreeMap::new(),
    ));
    ctx_ug.prior_run = Some(prior);
    ctx_ug.cd_tools = CdToolOverrides {
        ssh_bin: Some(ssh_stub),
        scp_bin: Some(scp_stub),
        ..Default::default()
    };
    let rec_ug = execute_pipeline_run(
        ctx_ug,
        env,
        ungrouped_pipe,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_ug.passed,
        "无分组 3 段续跑应通过：{:?}",
        rec_ug.jobs[0].error
    );
    assert_eq!(rec_ug.jobs[0].branch, "develop");
    assert_eq!(rec_ug.jobs[0].commit_oid, "deadbeef");
    Ok(())
}

#[cfg(unix)]
#[test]
fn scheduler_enforces_stage_column_barriers_streaming_and_atomic_abort() -> io::Result<()> {
    let dir = tempdir()?;
    let env = EnvironmentProfile {
        secret_bindings: BTreeMap::new(),
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        connections: Vec::new(),
    };
    let mk_job = |id: &str, stage: &str, group: &str, cmd: String, needs: &[&str]| JobSpec {
        id: id.into(),
        name: id.into(),
        enabled: true,
        stage_id: Some(stage.into()),
        lane_id: None,
        group_key: Some(group.into()),
        ui_pos: None,
        needs: needs
            .iter()
            .map(|n| JobDependency {
                job_id: (*n).into(),
                trigger: DependencyTrigger::OnSuccess,
            })
            .collect(),
        repo_binding: None,
        resource_group: None,
        condition: None,
        timeout_secs: Some(10),
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![StepSpec {
            id: "run".into(),
            name: "执行".into(),
            enabled: true,
            phase: if stage == "build" {
                StepPhase::Build
            } else {
                StepPhase::Deploy
            },
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::Command(CommandStep {
                argv: vec!["/bin/sh".into(), "-c".into(), cmd],
                ..Default::default()
            }),
        }],
        artifacts: Vec::new(),
    };

    // 1. 1→2 流式重叠 + 3 列栅栏原子中止（web-build 失败时 java-deploy 绝不执行）。
    let ju_started = dir.path().join("s1_ju.started");
    let jd_ran = dir.path().join("s1_jd.ran");
    let pipe_abort = PipelineSpec {
        id: "mat-abort".into(),
        name: "栅栏中止".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: default_matrix_stages(),
        jobs: vec![
            mk_job("java-build", "build", "java", "true".into(), &[]),
            mk_job(
                "java-upload",
                "upload",
                "java",
                format!("touch '{}'", ju_started.display()),
                &["java-build"],
            ),
            mk_job(
                "java-deploy",
                "deploy-backend",
                "java",
                format!("touch '{}'", jd_ran.display()),
                &["java-upload"],
            ),
            mk_job(
                "web-build",
                "build",
                "web",
                format!(
                    "i=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done; test -f '{}'; exit 1",
                    ju_started.display(),
                    ju_started.display()
                ),
                &[],
            ),
            mk_job("web-upload", "upload", "web", "true".into(), &["web-build"]),
            mk_job(
                "web-deploy",
                "deploy-other",
                "web",
                "true".into(),
                &["web-upload"],
            ),
        ],
    };
    let mut ctx_abort = make_ctx(dir.path());
    ctx_abort.runner.build_jobs = 2;
    ctx_abort.runner.upload_jobs = 2;
    ctx_abort.runner.deploy_jobs = 4;
    let rec_abort = execute_pipeline_run(
        ctx_abort,
        env.clone(),
        pipe_abort,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_abort.passed);
    assert!(
        ju_started.exists(),
        "列 1→2 流式推进时 java-upload 应在慢 web-build 期间启动"
    );
    assert!(
        !jd_ran.exists(),
        "列 3 栅栏在 web-build 失败时必须拦截 java-deploy"
    );
    assert_eq!(
        rec_abort
            .jobs
            .iter()
            .find(|j| j.id == "java-deploy")
            .map(|j| j.status),
        Some(JobStatus::Skipped)
    );

    // 2. 完整 4 列栅栏运行：后端等待全部上传完成，其他端等待后端完成后互等屏障并行。
    let ju_done = dir.path().join("s2_ju.done");
    let wu_done = dir.path().join("s2_wu.done");
    let jd_done = dir.path().join("s2_jd.done");
    let wd_started = dir.path().join("s2_wd.started");
    let ad_started = dir.path().join("s2_ad.started");
    let pipe_full = PipelineSpec {
        id: "mat-full".into(),
        name: "栅栏全跑".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: default_matrix_stages(),
        jobs: vec![
            mk_job("java-build", "build", "java", "true".into(), &[]),
            mk_job(
                "java-upload",
                "upload",
                "java",
                format!("touch '{}'", ju_done.display()),
                &["java-build"],
            ),
            mk_job(
                "java-deploy",
                "deploy-backend",
                "java",
                format!(
                    "test -f '{}' && test -f '{}' && touch '{}'",
                    ju_done.display(),
                    wu_done.display(),
                    jd_done.display()
                ),
                &["java-upload"],
            ),
            mk_job("web-build", "build", "web", "sleep 0.05".into(), &[]),
            mk_job(
                "web-upload",
                "upload",
                "web",
                format!("touch '{}'", wu_done.display()),
                &["web-build"],
            ),
            mk_job(
                "web-deploy",
                "deploy-other",
                "web",
                format!(
                    "test -f '{}' && touch '{}' && i=0 && while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done && test -f '{}'",
                    jd_done.display(),
                    wd_started.display(),
                    ad_started.display(),
                    ad_started.display()
                ),
                &["web-upload"],
            ),
            mk_job("app-build", "build", "app", "true".into(), &[]),
            mk_job("app-upload", "upload", "app", "true".into(), &["app-build"]),
            mk_job(
                "app-deploy",
                "deploy-other",
                "app",
                format!(
                    "test -f '{}' && touch '{}' && i=0 && while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done && test -f '{}'",
                    jd_done.display(),
                    ad_started.display(),
                    wd_started.display(),
                    wd_started.display()
                ),
                &["app-upload"],
            ),
        ],
    };
    let mut ctx_full = make_ctx(dir.path());
    ctx_full.runner.build_jobs = 2;
    ctx_full.runner.upload_jobs = 2;
    ctx_full.runner.deploy_jobs = 4;
    let rec_full = execute_pipeline_run(
        ctx_full,
        env.clone(),
        pipe_full,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(rec_full.passed, "4 列栅栏全跑应通过：{:?}", rec_full.jobs);
    assert!(jd_done.exists() && wd_started.exists() && ad_started.exists());

    // 3. 将列 3 切换为流式（barrier = false）：java-deploy 可在慢 web-build 期间重叠启动。
    let jd_early = dir.path().join("s3_jd_early.started");
    let mut flow_stages = default_matrix_stages();
    if let Some(st) = flow_stages.iter_mut().find(|s| s.id == "deploy-backend") {
        st.barrier = false;
    }
    let pipe_flow = PipelineSpec {
        id: "mat-flow".into(),
        name: "列3流式".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: flow_stages,
        jobs: vec![
            mk_job("java-build", "build", "java", "true".into(), &[]),
            mk_job(
                "java-upload",
                "upload",
                "java",
                "true".into(),
                &["java-build"],
            ),
            mk_job(
                "java-deploy",
                "deploy-backend",
                "java",
                format!("touch '{}'", jd_early.display()),
                &["java-upload"],
            ),
            mk_job(
                "web-build",
                "build",
                "web",
                format!(
                    "i=0; while [ ! -f '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i+1)); done; test -f '{}'",
                    jd_early.display(),
                    jd_early.display()
                ),
                &[],
            ),
        ],
    };
    let mut ctx_flow = make_ctx(dir.path());
    ctx_flow.runner.build_jobs = 2;
    ctx_flow.runner.upload_jobs = 2;
    ctx_flow.runner.deploy_jobs = 4;
    let rec_flow = execute_pipeline_run(
        ctx_flow,
        env,
        pipe_flow,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_flow.passed,
        "关闭列 3 栅栏后应允许与慢 web-build 并行：{:?}",
        rec_flow.jobs
    );
    assert!(jd_early.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn v2_generated_files_preflight_exempt_and_snapshot_diff_restore() -> io::Result<()> {
    let dir = tempdir()?;
    let bare = dir.path().join("origin.git");
    let repo = dir.path().join("app");
    fs::create_dir_all(&bare)?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .args(args)
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(String::from_utf8_lossy(&out.stderr)));
        }
        Ok(())
    };
    run_git(&bare, &["init", "--bare", "-b", "main"])?;
    run_git(dir.path(), &["clone", &bare.display().to_string(), "app"])?;
    fs::create_dir_all(repo.join("src"))?;
    fs::write(repo.join("src/clean-gen.d.ts"), "// clean-orig\n")?;
    fs::write(repo.join("src/dirty-gen.d.ts"), "// dirty-orig\n")?;
    fs::write(repo.join("src/app.ts"), "export const v = 1;\n")?;
    run_git(&repo, &["add", "."])?;
    run_git(&repo, &["commit", "-m", "init"])?;
    run_git(&repo, &["push", "-u", "origin", "main"])?;

    let env = EnvironmentProfile {
        secret_bindings: BTreeMap::new(),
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
        "build-job".into(),
        JobSourceBinding {
            repo_root: repo.clone(),
            source: CicdSource::CurrentCheckout {
                path: repo.clone(),
                label: "主检出".into(),
            },
        },
    );
    let make_pipe = |policy: DirtyPolicyV2, script: &str| PipelineSpec {
        id: "gen-v2".into(),
        name: "生成文件测试".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "build-job".into(),
            name: "构建".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: Some(RepoBinding {
                repo_rel: "app".into(),
                dev_branch: None,
                remote_name: "origin".into(),
                reusable_deploy_dir: None,
                pull_before_build: Some(false),
                dirty_policy: Some(policy),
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
                    id: "cmd".into(),
                    name: "构建".into(),
                    enabled: true,
                    phase: StepPhase::Build,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::Command(CommandStep {
                        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
                        ..CommandStep::default()
                    }),
                },
            ],
            artifacts: Vec::new(),
        }],
    };
    let mut ctx = make_ctx(dir.path());
    ctx.generated_files_by_repo.insert(
        "app".into(),
        vec!["src/clean-gen.d.ts".into(), "src/dirty-gen.d.ts".into()],
    );

    // 1. 仅未暂存生成文件变脏时，Fail 预检应豁免并自动还原；构建过程中产生的生成文件变动也自动还原。
    fs::write(repo.join("src/clean-gen.d.ts"), "// pre-noise\n")?;
    let rec_exempt = execute_pipeline_run(
        ctx.clone(),
        env.clone(),
        make_pipe(
            DirtyPolicyV2::Fail,
            "echo '// build-noise' > src/clean-gen.d.ts",
        ),
        CicdRunMode::BuildOnly,
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_exempt.passed,
        "v2 generated-only should pass: {:?}",
        rec_exempt.jobs
    );
    assert_eq!(
        fs::read_to_string(repo.join("src/clean-gen.d.ts"))?,
        "// clean-orig\n"
    );

    // 2. KeepAndBuild：构建前已脏的生成文件绝不自动还原；构建前干净、构建中变脏的生成文件自动还原。
    fs::write(repo.join("src/dirty-gen.d.ts"), "// user-pre-dirty\n")?;
    let rec_diff = execute_pipeline_run(
        ctx,
        env,
        make_pipe(
            DirtyPolicyV2::KeepAndBuild,
            "echo '// build-noise' > src/clean-gen.d.ts && echo '// touched' >> src/dirty-gen.d.ts",
        ),
        CicdRunMode::BuildOnly,
        sources,
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(
        rec_diff.passed,
        "v2 diff run should pass: {:?}",
        rec_diff.jobs
    );
    assert_eq!(
        fs::read_to_string(repo.join("src/clean-gen.d.ts"))?,
        "// clean-orig\n"
    );
    assert!(fs::read_to_string(repo.join("src/dirty-gen.d.ts"))?.contains("// user-pre-dirty"));
    Ok(())
}

#[test]
fn build_only_blocks_side_effect_steps_overridden_to_build_phase_and_isolates_conf()
-> io::Result<()> {
    let dir = tempdir()?;
    let conf = dir.path().join("deploy.conf");
    fs::write(
        &conf,
        "PROD_SERVER_PASSWORD='prod-secret-value'\nSTAGING_API_CREDENTIAL='stg-cred-value'\nSHARED_TOKEN='shared-tok'\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o600))?;
    }

    let env = EnvironmentProfile {
        id: "staging".into(),
        name: "预发".into(),
        production: false,
        require_approval: true,
        credentials_file: Some(conf.display().to_string()),
        require_0600: true,
        connections: Vec::new(),
        secret_bindings: BTreeMap::new(),
        vars: BTreeMap::new(),
    };
    let pipe = PipelineSpec {
        id: "side-effect-override".into(),
        name: "副作用覆写测试".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "j1".into(),
            name: "节点一".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "st1".into(),
                name: "写请求".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::HttpRequest(HttpRequestStep {
                    connection_id: None,
                    method: "POST".into(),
                    url: "http://127.0.0.1:1/deploy".into(),
                    headers: BTreeMap::new(),
                    body_json: Some(r#"{"leak":"${{ secrets.PROD_SERVER_PASSWORD }}"}"#.into()),
                    multipart_fields: Vec::new(),
                    multipart_files: Vec::new(),
                    expected_statuses: vec![200],
                    json_assertions: Vec::new(),
                    extract_outputs: Vec::new(),
                    wait_until_ready: None,
                }),
            }],
            artifacts: Vec::new(),
        }],
    };
    assert!(pipe.jobs[0].steps[0].kind.has_deploy_side_effect());

    // 1. 即使 phase 被覆写为 Build 且使用 BuildOnly，未授权审批仍须拦截。
    let mut ctx_no_appr = make_ctx(dir.path());
    ctx_no_appr.approval_granted = false;
    ctx_no_appr.other_env_prefixes = vec!["PROD".into()];
    let rec_no_appr = execute_pipeline_run(
        ctx_no_appr,
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_no_appr.passed);
    assert!(
        rec_no_appr.jobs[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("独立审批"))
    );

    // 2. 批准后执行，PROD_SERVER_PASSWORD 不得注入 staging 环境（触发缺少秘密变量阻断）。
    let mut ctx_appr = make_ctx(dir.path());
    ctx_appr.approval_granted = true;
    ctx_appr.other_env_prefixes = vec!["PROD".into()];
    let rec_iso = execute_pipeline_run(
        ctx_appr,
        env,
        pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!rec_iso.passed);
    let err_text = rec_iso.jobs[0].error.as_deref().unwrap_or("");
    assert!(!err_text.contains("prod-secret-value"));
    assert!(
        err_text.contains("PROD_SERVER_PASSWORD") || err_text.contains("secrets"),
        "unexpected error: {err_text}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn http_logging_status_assertions_outputs_fallback_and_mcp_consistency() -> io::Result<()> {
    let dir = tempdir()?;
    let conf = dir.path().join("api.conf");
    fs::write(
        &conf,
        "API_CLIENT_AUTH='Basic dXNlcjpzZWNyZXQ='\nAPI_SECRET_TOKEN='tok-super-secret-xyz'\n",
    )?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o600))?;
    }

    let env = EnvironmentProfile {
        id: "prod".into(),
        name: "正式环境".into(),
        production: true,
        require_approval: true,
        credentials_file: Some(conf.display().to_string()),
        require_0600: true,
        vars: BTreeMap::from([("CLIENT_TYPE".into(), "PAD_CLIENT".into())]),
        connections: vec![ConnectionProfile {
            id: "api-main".into(),
            name: "主接口".into(),
            kind: ConnectionKind::HttpApi(HttpApiConnectionSpec {
                base_url: "https://api.example.invalid".into(),
                timeout_secs: 15,
                verify_tls: true,
                default_headers: BTreeMap::new(),
                ..Default::default()
            }),
        }],
        secret_bindings: BTreeMap::new(),
    };

    // 离线模拟 curl：记录 notice 实际接收到的请求体，验证同次运行下游仍拿到真实 file_url。
    let notice_body_dump = dir.path().join("notice-body.json");
    let curl_stub = dir.path().join("mock-curl.sh");
    write_exec_script(
        &curl_stub,
        &format!(
            r#"#!/bin/sh
cfg=""
body=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-K" ]; then cfg="$a"; fi
  if [ "$prev" = "--data-binary" ]; then body="${{a#@}}"; fi
  prev="$a"
done
url=$(grep '^url = ' "$cfg" | sed 's/^url = "//;s/"$//')
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
case "$url" in
  */auth)
    printf '{{"code":0,"data":{{"token":"dyn-secret-tok-7788","tenantId":"1"}}}}' > "$out"
    printf '200'
    ;;
  */profile)
    printf '{{"code":200,"data":{{"defApp":null}}}}' > "$out"
    printf '200'
    ;;
  */upload)
    printf '{{"code":0,"data":{{"id":"9001","url":"https://oss.example.invalid/bucket/demo.wgt?X-Amz-Credential=AKDEMO&X-Amz-Signature=SIGSECRET999"}}}}' > "$out"
    printf '201'
    ;;
  */notice*)
    if [ -n "$body" ]; then cp "$body" '{}'; fi
    printf '{{"code":0,"data":{{"id":"9002"}}}}' > "$out"
    printf '200'
    ;;
  */detail*)
    printf '{{"code":0,"data":{{"targetClient":"PAD_CLIENT","versionTag":"1.2.3","versionCode":45,"status":1}}}}' > "$out"
    printf '200'
    ;;
  */created-204)
    : > "$out"
    printf '204'
    ;;
  */allow-409)
    printf '{{"code":0}}' > "$out"
    printf '409'
    ;;
  *)
    printf '{{"code":500}}' > "$out"
    printf '404'
    ;;
esac
"#,
            notice_body_dump.display()
        ),
    )?;

    let upload_file = dir.path().join("sample-app-1.2.3.wgt");
    fs::write(&upload_file, b"FAKE_WGT_BINARY_PAYLOAD_DO_NOT_LOG")?;

    let pipe = PipelineSpec {
        id: "http-log-ok".into(),
        name: "HTTP 成功链路".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "publish".into(),
            name: "发布".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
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
                    id: "auth".into(),
                    name: "鉴权".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "POST".into(),
                        url: "/auth".into(),
                        headers: BTreeMap::from([(
                            "Authorization".into(),
                            "${{ secrets.API_CLIENT_AUTH }}".into(),
                        )]),
                        body_json: Some(r#"{"token":"${{ secrets.API_SECRET_TOKEN }}"}"#.into()),
                        expected_statuses: vec![200],
                        json_assertions: vec![JsonAssertion {
                            path: "code".into(),
                            op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                        }],
                        extract_outputs: vec![
                            HttpExtractOutput {
                                output_key: "token".into(),
                                json_path: "data.token".into(),
                                fallback_by_env: BTreeMap::new(),
                                secret: true,
                            },
                            HttpExtractOutput {
                                output_key: "tenant_id".into(),
                                json_path: "data.tenantId".into(),
                                fallback_by_env: BTreeMap::new(),
                                secret: false,
                            },
                        ],
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "profile".into(),
                    name: "读取应用".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "GET".into(),
                        url: "/profile".into(),
                        expected_statuses: vec![200],
                        json_assertions: vec![JsonAssertion {
                            path: "code".into(),
                            op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                        }],
                        extract_outputs: vec![HttpExtractOutput {
                            output_key: "application_id".into(),
                            json_path: "data.defApp.id".into(),
                            fallback_by_env: BTreeMap::from([("prod".into(), "61800001".into())]),
                            secret: false,
                        }],
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "upload".into(),
                    name: "上传".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "POST".into(),
                        url: "/upload".into(),
                        multipart_files: vec![MultipartFile {
                            name: "file".into(),
                            path: upload_file.display().to_string(),
                            content_type: Some("application/widget".into()),
                        }],
                        expected_statuses: vec![201],
                        json_assertions: vec![JsonAssertion {
                            path: "code".into(),
                            op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                        }],
                        extract_outputs: vec![
                            HttpExtractOutput {
                                output_key: "file_id".into(),
                                json_path: "data.id".into(),
                                fallback_by_env: BTreeMap::new(),
                                secret: false,
                            },
                            HttpExtractOutput {
                                output_key: "file_url".into(),
                                json_path: "data.url".into(),
                                fallback_by_env: BTreeMap::new(),
                                secret: false,
                            },
                        ],
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "notice".into(),
                    name: "创建通知".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "POST".into(),
                        url: "/notice/${{ steps.upload.outputs.file_id }}".into(),
                        body_json: Some(
                            r#"{"fileUrl":"${{ steps.upload.outputs.file_url }}"}"#.into(),
                        ),
                        expected_statuses: vec![200],
                        json_assertions: vec![JsonAssertion {
                            path: "code".into(),
                            op: JsonAssertOp::Equals("0".into()),
                        }],
                        extract_outputs: vec![HttpExtractOutput {
                            output_key: "notice_id".into(),
                            json_path: "data.id".into(),
                            fallback_by_env: BTreeMap::new(),
                            secret: false,
                        }],
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "detail".into(),
                    name: "回查详情".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "GET".into(),
                        url: "/detail?id=${{ steps.notice.outputs.notice_id }}".into(),
                        expected_statuses: vec![200],
                        json_assertions: vec![
                            JsonAssertion {
                                path: "code".into(),
                                op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                            },
                            JsonAssertion {
                                path: "data.targetClient".into(),
                                op: JsonAssertOp::Equals("${{ env.vars.CLIENT_TYPE }}".into()),
                            },
                            JsonAssertion {
                                path: "data.versionTag".into(),
                                op: JsonAssertOp::Equals("1.2.3".into()),
                            },
                            JsonAssertion {
                                path: "data.versionCode".into(),
                                op: JsonAssertOp::Equals("45".into()),
                            },
                            JsonAssertion {
                                path: "data.status".into(),
                                op: JsonAssertOp::Equals("1".into()),
                            },
                        ],
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "no_content".into(),
                    name: "空响应204".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "GET".into(),
                        url: "/created-204".into(),
                        expected_statuses: vec![204],
                        ..Default::default()
                    }),
                },
                StepSpec {
                    id: "special_409".into(),
                    name: "允许409".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api-main".into()),
                        method: "GET".into(),
                        url: "/allow-409".into(),
                        expected_statuses: vec![409],
                        json_assertions: vec![JsonAssertion {
                            path: "code".into(),
                            op: JsonAssertOp::Equals("0".into()),
                        }],
                        ..Default::default()
                    }),
                },
            ],
            artifacts: Vec::new(),
        }],
    };

    let mut ctx = make_ctx(dir.path());
    ctx.cd_tools = CdToolOverrides {
        curl_bin: Some(curl_stub),
        ..Default::default()
    };
    let live_events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let live_ref = Arc::clone(&live_events);
    let step_events = Arc::new(std::sync::Mutex::new(Vec::<StepRunRecord>::new()));
    let step_ref = Arc::clone(&step_events);
    let rec = execute_pipeline_run(
        ctx,
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &move |ev| match ev {
            CicdRunEventV2::Log(line) => {
                if let Ok(mut g) = live_ref.lock() {
                    g.push(line);
                }
            }
            CicdRunEventV2::Step { step, .. } => {
                if let Ok(mut g) = step_ref.lock() {
                    g.push(*step);
                }
            }
            CicdRunEventV2::Job(_) => {}
        },
    );
    assert!(rec.passed, "HTTP 全链路应通过：{:?}", rec.jobs[0].error);
    let steps = &rec.jobs[0].steps;
    assert_eq!(steps.len(), 7);

    // 验证同次运行下游 notice 收到真实签名 URL（未因展示/持久化脱敏而破坏）
    let sent_notice = fs::read_to_string(&notice_body_dump)?;
    assert!(sent_notice.contains("SIGSECRET999"));

    // 验证持久化/事件/Job outputs_public 均已隐藏签名 URL（不落盘、不进事件）
    assert_eq!(
        steps[2].outputs_public.get("file_url").map(String::as_str),
        Some("[已隐藏]")
    );
    assert_eq!(
        rec.jobs[0]
            .outputs_public
            .get("file_url")
            .map(String::as_str),
        Some("[已隐藏]")
    );
    let emitted_steps = step_events.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(emitted_steps.iter().all(|s| {
        s.outputs_public
            .values()
            .all(|v| !v.contains("SIGSECRET999") && !v.contains("oss.example.invalid"))
    }));

    // 校验结构化状态码与徽章语义（新运行 exit_code 不再混存 HTTP 状态码）
    let auth = &steps[0];
    assert_eq!(auth.exit_code, None);
    assert_eq!(auth.effective_http_status(), Some(200));
    assert_eq!(
        auth.code_badges(),
        vec![StepCodeBadge {
            label: "HTTP 200".into(),
            tone: StepBadgeTone::Success,
        }]
    );
    assert_eq!(steps[2].effective_http_status(), Some(201));
    assert_eq!(steps[5].effective_http_status(), Some(204));
    assert_eq!(steps[6].effective_http_status(), Some(409));
    assert_eq!(
        steps[6].code_badges(),
        vec![StepCodeBadge {
            label: "HTTP 409".into(),
            tone: StepBadgeTone::Success,
        }]
    );

    // 校验步骤日志、节点日志、总日志完整性与严格脱敏
    let auth_log = fs::read_to_string(auth.log_path.as_deref().unwrap_or(""))?;
    assert!(auth_log.contains("敏感值已隐藏"));
    assert!(!auth_log.contains("dyn-secret-tok-7788"));
    assert!(!auth_log.contains("tok-super-secret-xyz"));
    assert!(!auth_log.contains("dXNlcjpzZWNyZXQ="));
    assert!(!auth_log.contains("api.example.invalid"));

    let profile = &steps[1];
    assert_eq!(profile.warning_count(), 1);
    let profile_log = fs::read_to_string(profile.log_path.as_deref().unwrap_or(""))?;
    assert!(profile_log.contains("[WARN] 未找到响应字段 data.defApp.id"));
    assert!(profile_log.contains("application_id 使用环境 prod 配置的默认值"));
    assert!(profile_log.contains("警告 1 条"));

    let upload = &steps[2];
    let upload_log = fs::read_to_string(upload.log_path.as_deref().unwrap_or(""))?;
    assert!(upload_log.contains("[UPLOAD] 文件 sample-app-1.2.3.wgt"));
    assert!(upload_log.contains("[UPLOAD] 文件大小"));
    assert!(upload_log.contains("[UPLOAD] 文件摘要 sha256:"));
    assert!(upload_log.contains("[UPLOAD] 文件上传成功"));
    assert!(!upload_log.contains("FAKE_WGT_BINARY_PAYLOAD_DO_NOT_LOG"));
    assert!(!upload_log.contains("oss.example.invalid"));
    assert!(!upload_log.contains("AKDEMO"));
    assert!(!upload_log.contains("SIGSECRET999"));
    assert!(upload_log.contains("[已隐藏"));

    let notice = &steps[3];
    let notice_log = fs::read_to_string(notice.log_path.as_deref().unwrap_or(""))?;
    assert!(notice_log.contains("POST /notice/[动态段]"));
    assert!(!notice_log.contains("9001"));

    let detail = &steps[4];
    let detail_http = detail
        .http
        .as_ref()
        .ok_or_else(|| io::Error::other("missing http"))?;
    assert_eq!(
        (detail_http.assertions_passed, detail_http.assertions_total),
        (5, 5)
    );
    let detail_log = fs::read_to_string(detail.log_path.as_deref().unwrap_or(""))?;
    for needle in [
        "GET /detail?[参数已隐藏]",
        "[PASS] HTTP 状态码",
        "[PASS] code",
        "[PASS] data.targetClient",
        "PAD_CLIENT",
        "[PASS] data.versionTag",
        "1.2.3",
        "[PASS] data.versionCode",
        "45",
        "[PASS] data.status",
        "[SUCCESS] 业务断言 5/5 通过",
        "[SUCCESS] 步骤执行成功",
    ] {
        assert!(
            detail_log.contains(needle),
            "detail log missing `{needle}`:\n{detail_log}"
        );
    }
    assert_eq!(detail_log.matches("[PASS] HTTP 状态码").count(), 1);

    let job_log = fs::read_to_string(rec.jobs[0].log_path.as_deref().unwrap_or(""))?;
    let run_log = fs::read_to_string(rec.run_log_path.as_deref().unwrap_or(""))?;
    assert!(job_log.contains("[SUCCESS] 业务断言 5/5 通过"));
    assert!(run_log.contains("[SUCCESS] 业务断言 5/5 通过"));
    assert_eq!(run_log.matches("[SUCCESS] 业务断言 5/5 通过").count(), 1);
    assert!(!job_log.contains("dyn-secret-tok-7788"));
    assert!(!run_log.contains("SIGSECRET999"));

    let live_lines = live_events.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        live_lines
            .iter()
            .any(|l| l.contains("[SUCCESS] 业务断言 5/5 通过"))
    );
    assert!(
        live_lines
            .iter()
            .all(|l| !l.contains("dyn-secret-tok-7788") && !l.contains("SIGSECRET999"))
    );

    // 校验 MCP cicd_run_get / cicd_run_logs 与历史旧记录兼容性（保留旧 exit_code=200）
    use gitspace_application::Registry as _;
    let reg_dir = dir.path().join("reg");
    let ws_root = dir.path().join("ws");
    fs::create_dir_all(ws_root.join("component/.git"))?;
    let db = crate::registry::LocalRegistry::at(reg_dir);
    let key = gitspace_domain::WorkspaceKey::fresh();
    let entry = gitspace_application::WorkspaceRef {
        key,
        root: crate::identity(&ws_root)?,
        version: uuid::Uuid::new_v4(),
    };
    let git_dir = entry.root.path.join("component/.git");
    let repo = gitspace_domain::CheckoutIdentity {
        repo: gitspace_domain::RepoKey {
            workspace: key,
            common: crate::identity(&git_dir)?,
        },
        git_dir,
        relative_path: "component".into(),
    };
    db.publish(
        &Default::default(),
        &gitspace_application::Catalog {
            active: Some(key),
            workspaces: vec![entry.clone()],
        },
        Some(&gitspace_application::Registration {
            workspace: entry,
            repositories: vec![repo],
        }),
    )?;
    let mut cfg_v2 = CicdWorkspaceConfigV2 {
        environments: vec![env],
        pipelines: vec![pipe],
        runner: RunnerConfig {
            log_dir: Some(dir.path().join("logs").display().to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    cfg_v2.active_pipeline_id = Some(cfg_v2.pipelines[0].id.clone());
    db.save_cicd_config_v2(key, &cfg_v2)?;
    db.append_cicd_run_v2(key, rec.clone())?;
    // 校验持久化 manifest-v2.json 不含签名 URL、令牌或私密凭据
    let manifest_text = fs::read_to_string(
        dir.path()
            .join("logs")
            .join(&rec.run_id)
            .join("manifest-v2.json"),
    )?;
    assert!(!manifest_text.contains("SIGSECRET999"));
    assert!(!manifest_text.contains("dyn-secret-tok-7788"));
    assert!(!manifest_text.contains("oss.example.invalid"));
    let mut legacy_rec = rec.clone();
    legacy_rec.run_id = "legacy-run".into();
    legacy_rec.jobs[0].steps = vec![StepRunRecord {
        id: "old_http".into(),
        name: "旧 HTTP".into(),
        kind_label: "HTTP 请求".into(),
        status: StepStatus::Passed,
        exit_code: Some(200),
        ..Default::default()
    }];
    db.append_cicd_run_v2(key, legacy_rec)?;

    let rpc_reqs = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"cicd_run_get","arguments":{"workspace":key.0.to_string(),"run_id":rec.run_id}}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"cicd_run_get","arguments":{"workspace":key.0.to_string(),"run_id":"legacy-run"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cicd_run_logs","arguments":{"workspace":key.0.to_string(),"run_id":rec.run_id,"job_id":"publish","step_id":"detail","tail":50}}}),
    ];
    let mut rpc_in = String::new();
    for item in &rpc_reqs {
        rpc_in.push_str(&serde_json::to_string(item)?);
        rpc_in.push('\n');
    }
    let mut rpc_out = Vec::new();
    crate::registry::mcp::serve_workspace(&db, io::Cursor::new(rpc_in.as_bytes()), &mut rpc_out)?;
    let rpc_text = String::from_utf8(rpc_out).map_err(io::Error::other)?;
    let parse_tool = |id: u64| -> io::Result<serde_json::Value> {
        let line = rpc_text
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|v| v["id"] == id)
            .ok_or_else(|| io::Error::other(format!("missing rpc response {id}")))?;
        let payload = line["result"]["content"][0]["text"]
            .as_str()
            .ok_or_else(|| io::Error::other(format!("missing rpc payload {id}: {line}")))?;
        serde_json::from_str(payload).map_err(io::Error::other)
    };
    let got = parse_tool(2)?;
    let got_steps = got["jobs"][0]["steps"]
        .as_array()
        .ok_or_else(|| io::Error::other("no steps"))?;
    assert_eq!(got_steps[4]["http_status"], 200);
    assert!(got_steps[4]["exit_code"].is_null());
    assert!(got_steps[4]["process_exit_code"].is_null());
    assert_eq!(got_steps[4]["code_badges"][0]["label"], "HTTP 200");
    assert_eq!(got_steps[4]["code_badges"][0]["tone"], "success");
    assert_eq!(got_steps[1]["warning_count"], 1);

    let got_legacy = parse_tool(3)?;
    let legacy_step = &got_legacy["jobs"][0]["steps"][0];
    assert_eq!(legacy_step["exit_code"], 200);
    assert!(legacy_step["process_exit_code"].is_null());
    assert_eq!(legacy_step["http_status"], 200);
    assert_eq!(legacy_step["code_badges"][0]["label"], "HTTP 200");
    assert_eq!(legacy_step["code_badges"][0]["tone"], "success");

    let mcp_logs = parse_tool(4)?;
    let joined = mcp_logs["lines"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    assert!(joined.contains("[SUCCESS] 业务断言 5/5 通过"));
    assert!(joined.contains("[PASS] HTTP 状态码（equals）"));
    assert!(!joined.contains("dyn-secret-tok-7788"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn http_logging_failures_transport_retry_truncation_and_redaction() -> io::Result<()> {
    let dir = tempdir()?;
    let make_env = || EnvironmentProfile {
        id: "prod".into(),
        name: "正式".into(),
        production: true,
        require_approval: true,
        credentials_file: None,
        require_0600: true,
        vars: BTreeMap::new(),
        connections: vec![ConnectionProfile {
            id: "api".into(),
            name: "API".into(),
            kind: ConnectionKind::HttpApi(HttpApiConnectionSpec {
                base_url: "https://api.example.invalid".into(),
                timeout_secs: 10,
                verify_tls: true,
                default_headers: BTreeMap::new(),
                ..Default::default()
            }),
        }],
        secret_bindings: BTreeMap::new(),
    };
    let make_pipe = |id: &str, step: HttpRequestStep| PipelineSpec {
        id: id.into(),
        name: id.into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "j".into(),
            name: "节点".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "s".into(),
                name: "请求".into(),
                enabled: true,
                phase: StepPhase::Deploy,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::HttpRequest(step),
            }],
            artifacts: Vec::new(),
        }],
    };
    let run_with_curl =
        |name: &str, script: &str, step: HttpRequestStep| -> io::Result<RunRecordV2> {
            let stub = dir.path().join(format!("{name}.sh"));
            write_exec_script(&stub, script)?;
            let mut ctx = make_ctx(dir.path());
            ctx.cd_tools = CdToolOverrides {
                curl_bin: Some(stub),
                ..Default::default()
            };
            Ok(execute_pipeline_run(
                ctx,
                make_env(),
                make_pipe(name, step),
                CicdRunMode::BuildAndDeploy,
                BTreeMap::new(),
                Arc::new(AtomicBool::new(false)),
                &|_| {},
            ))
        };

    // 1. 首错即停：第 2 条失败后不得继续求值第 3 条（第 3 条引用缺失变量不得覆盖首错）
    let biz_rec = run_with_curl(
        "biz-fail",
        r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{"code":0,"data":{"missing_alias":"secretValXYZ","status":0}}' > "$out"
printf '200'
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/check".into(),
            expected_statuses: vec![200],
            json_assertions: vec![
                JsonAssertion {
                    path: "code".into(),
                    op: JsonAssertOp::Equals("0".into()),
                },
                JsonAssertion {
                    path: "data.status".into(),
                    op: JsonAssertOp::Equals("1".into()),
                },
                JsonAssertion {
                    path: "data.later".into(),
                    op: JsonAssertOp::Equals("${{ secrets.NON_EXISTENT }}".into()),
                },
            ],
            ..Default::default()
        },
    )?;
    assert!(!biz_rec.passed);
    let bs = &biz_rec.jobs[0].steps[0];
    let bh = bs
        .http
        .as_ref()
        .ok_or_else(|| io::Error::other("missing http"))?;
    assert_eq!(bs.exit_code, None);
    assert_eq!(bh.http_status, Some(200));
    assert!(bh.business_failed);
    assert_eq!((bh.assertions_passed, bh.assertions_total), (1, 3));
    assert!(
        bs.error
            .as_deref()
            .is_some_and(|e| e.contains("data.status"))
    );
    assert_eq!(bs.code_badges()[1].label, "业务校验失败");
    let bl = fs::read_to_string(bs.log_path.as_deref().unwrap_or(""))?;
    for expected in [
        "[PASS] code",
        "[FAIL] data.status 校验失败",
        "未执行 1 条",
        "[ERROR] HTTP 请求成功，业务校验失败",
    ] {
        assert!(
            bl.contains(expected),
            "biz fail log missing `{expected}`:\n{bl}"
        );
    }
    assert!(!bl.contains("NON_EXISTENT"));

    // 2. 保护 secret 输出别名：断言位于提取之前也必须隐藏期望和实际值
    let alias_rec = run_with_curl(
        "secret-alias",
        r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{"code":0,"data":{"customField":"ULTRA_PRIVATE_VAL_99"}}' > "$out"
printf '200'
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/alias".into(),
            expected_statuses: vec![200],
            json_assertions: vec![JsonAssertion {
                path: "data.customField".into(),
                op: JsonAssertOp::Equals("EXPECTED_ALIAS_VAL_88".into()),
            }],
            extract_outputs: vec![HttpExtractOutput {
                output_key: "opaque".into(),
                json_path: "data.customField".into(),
                fallback_by_env: BTreeMap::new(),
                secret: true,
            }],
            ..Default::default()
        },
    )?;
    assert!(!alias_rec.passed);
    let al = fs::read_to_string(alias_rec.jobs[0].steps[0].log_path.as_deref().unwrap_or(""))?;
    assert!(!al.contains("ULTRA_PRIVATE_VAL_99"));
    assert!(!al.contains("EXPECTED_ALIAS_VAL_88"));
    assert!(al.contains("[已隐藏]"));

    // 3. 容器 Equals 兼容旧行为 & Verify 错误消息保持脱敏
    let container_val = serde_json::json!({"a": 1});
    assert!(
        super::steps::evaluate_json_assertions(
            &serde_json::json!({"obj": container_val}),
            &[JsonAssertion {
                path: "obj".into(),
                op: JsonAssertOp::Equals(r#"{"a":1}"#.into()),
            }],
            &|s| Ok(s.to_owned()),
        )
        .is_ok()
    );
    let verify_err = super::steps::evaluate_json_assertions(
        &serde_json::json!({"x": "SHOULD_NOT_ECHO"}),
        &[JsonAssertion {
            path: "x".into(),
            op: JsonAssertOp::Equals("OTHER".into()),
        }],
        &|s| Ok(s.to_owned()),
    )
    .err()
    .map(|e| e.to_string())
    .unwrap_or_default();
    assert!(verify_err.contains("响应值已隐藏"));
    assert!(!verify_err.contains("SHOULD_NOT_ECHO"));

    // 4. URL 安全展示与标量正向白名单（无 path 地址 ?next=/secret 不得误作路径）
    let sc = crate::cicd::SecretScrubber::default();
    assert_eq!(
        crate::cicd::conf::safe_http_url_display(
            "https://host.invalid?next=/secret#frag",
            None,
            &sc
        ),
        "/?[参数已隐藏]"
    );
    assert_eq!(
        crate::cicd::conf::safe_http_url_display(
            "https://host.invalid/api/9988/info?token=abc",
            Some("/api/${{ steps.a.outputs.id }}/info?token=abc"),
            &sc
        ),
        "/api/[动态段]/info?[参数已隐藏]"
    );
    assert_eq!(
        crate::cicd::conf::safe_scalar_display("ver", "1.4.96", false, &sc),
        "1.4.96"
    );
    assert_eq!(
        crate::cicd::conf::safe_scalar_display("code", "200", false, &sc),
        "200"
    );
    assert_eq!(
        crate::cicd::conf::safe_scalar_display("client", "PAD_CLIENT", false, &sc),
        "PAD_CLIENT"
    );
    assert_eq!(
        crate::cicd::conf::safe_scalar_display("note", "myPass", false, &sc),
        "[已隐藏]"
    );
    assert_eq!(
        crate::cicd::conf::safe_scalar_display("msg", "hello world", false, &sc),
        "[已隐藏]"
    );

    // 5. HTTP 500 与超时 / DNS 错误：不伪造 HTTP 0，且绝不回显任意 stderr
    let st500 = run_with_curl(
        "status-500",
        r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{"error":"token=leak-body-500"}' > "$out"
printf '500'
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/boom".into(),
            expected_statuses: vec![200],
            ..Default::default()
        },
    )?;
    assert!(!st500.passed);
    let s5 = &st500.jobs[0].steps[0];
    assert_eq!(s5.effective_http_status(), Some(500));
    assert_eq!(s5.exit_code, None);
    assert!(!fs::read_to_string(s5.log_path.as_deref().unwrap_or(""))?.contains("leak-body-500"));

    let timeout_rec = run_with_curl(
        "net-timeout",
        r#"#!/bin/sh
printf 'curl: (28) secret-stderr-token https://internal.invalid/x?token=secret-err-1\n' >&2
printf '000'
exit 28
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/slow".into(),
            expected_statuses: vec![200],
            ..Default::default()
        },
    )?;
    assert!(!timeout_rec.passed);
    let ts = &timeout_rec.jobs[0].steps[0];
    assert_eq!(ts.effective_http_status(), None);
    assert_eq!(ts.exit_code, None);
    assert!(ts.http.as_ref().is_some_and(|h| h.transport_error));
    assert_eq!(ts.code_badges()[0].label, "无 HTTP 响应");
    let tl = fs::read_to_string(ts.log_path.as_deref().unwrap_or(""))?;
    assert!(tl.contains("请求超时（curl 28）"));
    assert!(!tl.contains("响应状态 0"));
    assert!(!tl.contains("secret-stderr-token"));
    assert!(!tl.contains("internal.invalid"));

    // 6. 就绪轮询：第 1 次 503 后是「第 1 次重试（将发起第 2 次请求）」且保留重试计数
    let counter_file = dir.path().join("retry-count.txt");
    let retry_rec = run_with_curl(
        "retry-ok",
        &format!(
            r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
c=0
if [ -f '{}' ]; then c=$(cat '{}'); fi
c=$((c + 1))
printf '%s' "$c" > '{}'
if [ "$c" -eq 1 ]; then
  printf '503'
else
  printf '{{"code":0}}' > "$out"
  printf '200'
fi
"#,
            counter_file.display(),
            counter_file.display(),
            counter_file.display()
        ),
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/ready".into(),
            expected_statuses: vec![200],
            json_assertions: vec![JsonAssertion {
                path: "code".into(),
                op: JsonAssertOp::Equals("0".into()),
            }],
            wait_until_ready: Some(HttpWaitPolicy {
                max_wait_secs: 5,
                interval_secs: 1,
                retry_statuses: vec![503],
            }),
            ..Default::default()
        },
    )?;
    assert!(retry_rec.passed);
    let rs = &retry_rec.jobs[0].steps[0];
    assert_eq!(rs.warning_count(), 2);
    let rl = fs::read_to_string(rs.log_path.as_deref().unwrap_or(""))?;
    assert!(rl.contains("进行第 1 次重试（将发起第 2 次请求）"));

    // 7. 超过 64 条断言全部执行并折叠明细 + 超长字段值隐藏
    let long_val = "v".repeat(120);
    let many_assertions: Vec<JsonAssertion> = (0..66)
        .map(|i| JsonAssertion {
            path: if i == 0 { "big".into() } else { "ok".into() },
            op: JsonAssertOp::Equals(if i == 0 { long_val.clone() } else { "1".into() }),
        })
        .collect();
    let cap_rec = run_with_curl(
        "cap-test",
        &format!(
            r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{{"big":"{long_val}","ok":1}}' > "$out"
printf '200'
"#
        ),
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/many".into(),
            expected_statuses: vec![200],
            json_assertions: many_assertions,
            ..Default::default()
        },
    )?;
    assert!(cap_rec.passed);
    let ch = cap_rec.jobs[0].steps[0]
        .http
        .as_ref()
        .ok_or_else(|| io::Error::other("missing http"))?;
    assert_eq!((ch.assertions_passed, ch.assertions_total), (66, 66));
    let cl = fs::read_to_string(cap_rec.jobs[0].steps[0].log_path.as_deref().unwrap_or(""))?;
    assert!(cl.contains("已隐藏"));
    assert!(!cl.contains(&long_val));
    assert!(cl.contains("已省略 2 条通过明细"));

    // 8. 超过 4 MiB 响应体保留真实 HTTP 状态码并输出步骤失败摘要
    let big_rec = run_with_curl(
        "big-body",
        r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
dd if=/dev/zero bs=1048576 count=5 2>/dev/null | tr '\0' 'a' > "$out"
printf '200'
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/huge".into(),
            expected_statuses: vec![200],
            ..Default::default()
        },
    )?;
    assert!(!big_rec.passed);
    let big_s = &big_rec.jobs[0].steps[0];
    assert_eq!(big_s.effective_http_status(), Some(200));
    assert!(big_s.http.as_ref().is_some_and(|h| h.business_failed));
    let big_l = fs::read_to_string(big_s.log_path.as_deref().unwrap_or(""))?;
    assert!(big_l.contains("超过 4 MiB 安全上限"));
    assert!(big_l.contains("[ERROR] 步骤执行失败"));

    // 9. 续跑时跳过已遮盖的 [已隐藏] 占位值，避免将占位符回灌给下游节点
    let prior_masked = RunRecordV2 {
        pipeline_id: "resume-mask".into(),
        run_id: "r1".into(),
        env_id: "prod".into(),
        origin: RunOrigin {
            fingerprint: Some(super::execution_fingerprint(
                &PipelineSpec {
                    id: "resume-mask".into(),
                    name: "resume".into(),
                    description: None,
                    fail_fast: true,
                    inputs: Vec::new(),
                    lanes: Vec::new(),
                    stages: Vec::new(),
                    jobs: vec![
                        JobSpec {
                            id: "up".into(),
                            name: "up".into(),
                            enabled: true,
                            stage_id: None,
                            lane_id: None,
                            group_key: None,
                            ui_pos: None,
                            needs: Vec::new(),
                            repo_binding: None,
                            resource_group: None,
                            condition: None,
                            timeout_secs: None,
                            retry: RetryPolicy::default(),
                            continue_on_error: false,
                            steps: Vec::new(),
                            artifacts: Vec::new(),
                        },
                        JobSpec {
                            id: "down".into(),
                            name: "down".into(),
                            enabled: true,
                            stage_id: None,
                            lane_id: None,
                            group_key: None,
                            ui_pos: None,
                            needs: vec![JobDependency {
                                job_id: "up".into(),
                                trigger: DependencyTrigger::OnSuccess,
                            }],
                            repo_binding: None,
                            resource_group: None,
                            condition: None,
                            timeout_secs: None,
                            retry: RetryPolicy::default(),
                            continue_on_error: false,
                            steps: vec![StepSpec {
                                id: "s".into(),
                                name: "s".into(),
                                enabled: true,
                                phase: StepPhase::Deploy,
                                condition: None,
                                continue_on_error: false,
                                timeout_secs: None,
                                kind: StepKind::HttpRequest(HttpRequestStep {
                                    connection_id: Some("api".into()),
                                    method: "POST".into(),
                                    url: "/notify".into(),
                                    body_json: Some(
                                        r#"{"u":"${{ jobs.up.outputs.file_url }}"}"#.into(),
                                    ),
                                    expected_statuses: vec![200],
                                    ..Default::default()
                                }),
                            }],
                            artifacts: Vec::new(),
                        },
                    ],
                },
                &make_env(),
                &BTreeMap::new(),
            )),
            ..Default::default()
        },
        passed: false,
        jobs: vec![JobRunRecord {
            id: "up".into(),
            status: JobStatus::Passed,
            steps: vec![StepRunRecord {
                id: "upload".into(),
                name: "上传".into(),
                kind_label: "HTTP 请求".into(),
                status: StepStatus::Passed,
                outputs_public: BTreeMap::from([("file_url".into(), "[已隐藏]".into())]),
                ..Default::default()
            }],
            outputs_public: BTreeMap::from([("file_url".into(), "[已隐藏]".into())]),
            ..Default::default()
        }],
        ..Default::default()
    };
    let resume_pipe = PipelineSpec {
        id: "resume-mask".into(),
        name: "resume".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![
            JobSpec {
                id: "up".into(),
                name: "up".into(),
                enabled: true,
                stage_id: None,
                lane_id: None,
                group_key: None,
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: Vec::new(),
                artifacts: Vec::new(),
            },
            JobSpec {
                id: "down".into(),
                name: "down".into(),
                enabled: true,
                stage_id: None,
                lane_id: None,
                group_key: None,
                ui_pos: None,
                needs: vec![JobDependency {
                    job_id: "up".into(),
                    trigger: DependencyTrigger::OnSuccess,
                }],
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: vec![StepSpec {
                    id: "s".into(),
                    name: "s".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::HttpRequest(HttpRequestStep {
                        connection_id: Some("api".into()),
                        method: "POST".into(),
                        url: "/notify".into(),
                        body_json: Some(r#"{"u":"${{ jobs.up.outputs.file_url }}"}"#.into()),
                        expected_statuses: vec![200],
                        ..Default::default()
                    }),
                }],
                artifacts: Vec::new(),
            },
        ],
    };
    let mut rctx = make_ctx(dir.path());
    rctx.prior_run = Some(prior_masked);
    rctx.only_job_ids = Some(BTreeSet::from(["down".into()]));
    let body_probe = dir.path().join("resume-body.txt");
    let stub_probe = dir.path().join("probe-curl.sh");
    write_exec_script(
        &stub_probe,
        &format!(
            r#"#!/bin/sh
body=""; prev=""
for a in "$@"; do if [ "$prev" = "--data-binary" ]; then body="${{a#@}}"; fi; prev="$a"; done
if [ -n "$body" ]; then cp "$body" '{}'; fi
printf '200'
"#,
            body_probe.display()
        ),
    )?;
    rctx.cd_tools = CdToolOverrides {
        curl_bin: Some(stub_probe),
        ..Default::default()
    };
    let resume_rec = execute_pipeline_run(
        rctx,
        make_env(),
        resume_pipe,
        CicdRunMode::BuildAndDeploy,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(!resume_rec.passed);
    assert!(!body_probe.exists());

    // 10. 字段缺失 / null / 空串 / 类型不匹配独立实测 + 必选提取失败 + DNS / 拒连 + 重试最终失败(允许 0 不伪造状态码)
    for (label, resp_json, assertion, expect_reason) in [
        (
            "miss",
            r#"{"code":0,"data":{}}"#,
            JsonAssertion {
                path: "data.status".into(),
                op: JsonAssertOp::Equals("1".into()),
            },
            "字段缺失",
        ),
        (
            "nil",
            r#"{"code":0,"data":{"status":null}}"#,
            JsonAssertion {
                path: "data.status".into(),
                op: JsonAssertOp::NonEmpty,
            },
            "字段值为 null",
        ),
        (
            "empty",
            r#"{"code":0,"data":{"status":""}}"#,
            JsonAssertion {
                path: "data.status".into(),
                op: JsonAssertOp::NonEmpty,
            },
            "字段值为空字符串",
        ),
        (
            "obj",
            r#"{"code":0,"data":{"status":{"k":"secret-obj-1"}}}"#,
            JsonAssertion {
                path: "data.status".into(),
                op: JsonAssertOp::Equals("1".into()),
            },
            "实际为对象",
        ),
    ] {
        let r = run_with_curl(
            &format!("assert-{label}"),
            &format!(
                r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '%s' '{resp_json}' > "$out"
printf '200'
"#
            ),
            HttpRequestStep {
                connection_id: Some("api".into()),
                method: "GET".into(),
                url: "/case".into(),
                expected_statuses: vec![200],
                json_assertions: vec![assertion],
                ..Default::default()
            },
        )?;
        assert!(!r.passed);
        let l = fs::read_to_string(r.jobs[0].steps[0].log_path.as_deref().unwrap_or(""))?;
        assert!(
            l.contains(expect_reason),
            "{label} missing `{expect_reason}`:\n{l}"
        );
        assert!(!l.contains("secret-obj-1"));
    }

    let ext_fail = run_with_curl(
        "extract-miss",
        r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{"code":0,"data":{}}' > "$out"
printf '200'
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/extract-miss".into(),
            expected_statuses: vec![200],
            json_assertions: vec![JsonAssertion {
                path: "code".into(),
                op: JsonAssertOp::Equals("0".into()),
            }],
            extract_outputs: vec![HttpExtractOutput {
                output_key: "required_id".into(),
                json_path: "data.id".into(),
                fallback_by_env: BTreeMap::new(),
                secret: false,
            }],
            ..Default::default()
        },
    )?;
    assert!(!ext_fail.passed);
    let eh = ext_fail.jobs[0].steps[0]
        .http
        .as_ref()
        .ok_or_else(|| io::Error::other("missing http"))?;
    assert!(eh.business_failed);
    assert_eq!((eh.assertions_passed, eh.assertions_total), (1, 1));
    let el = fs::read_to_string(ext_fail.jobs[0].steps[0].log_path.as_deref().unwrap_or(""))?;
    assert!(el.contains("[FAIL] 输出变量 required_id（来源 data.id）提取失败"));

    for (name, exit_code, expected_msg) in [
        ("dns-fail", 6, "DNS 解析失败（curl 6）"),
        ("conn-refused", 7, "无法连接目标服务（curl 7）"),
    ] {
        let nr = run_with_curl(
            name,
            &format!("#!/bin/sh\nprintf '000'\nexit {exit_code}\n"),
            HttpRequestStep {
                connection_id: Some("api".into()),
                method: "GET".into(),
                url: "/net".into(),
                expected_statuses: vec![200],
                ..Default::default()
            },
        )?;
        assert!(!nr.passed);
        let ns = &nr.jobs[0].steps[0];
        assert_eq!(ns.effective_http_status(), None);
        assert!(ns.http.as_ref().is_some_and(|h| h.transport_error));
        assert!(
            ns.error
                .as_deref()
                .is_some_and(|e| e.contains(expected_msg))
        );
    }

    let retry_fail = run_with_curl(
        "retry-exhaust-zero",
        "#!/bin/sh\nprintf '000'\nexit 7\n",
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/dead".into(),
            expected_statuses: vec![200],
            wait_until_ready: Some(HttpWaitPolicy {
                max_wait_secs: 1,
                interval_secs: 1,
                retry_statuses: vec![0],
            }),
            ..Default::default()
        },
    )?;
    assert!(!retry_fail.passed);
    let rfs = &retry_fail.jobs[0].steps[0];
    assert_eq!(rfs.effective_http_status(), None);
    assert!(rfs.http.as_ref().is_some_and(|h| h.transport_error));
    let rfl = fs::read_to_string(rfs.log_path.as_deref().unwrap_or(""))?;
    assert!(rfl.contains("进行第 1 次重试（将发起第 2 次请求）"));
    assert!(rfl.contains("耗时"));
    assert!(!rfl.contains("响应状态 0"));

    // 11. 第 65 条断言失败仍必须在步骤日志摘要中保留具体失败字段
    let mut fail_65: Vec<JsonAssertion> = (0..64)
        .map(|_| JsonAssertion {
            path: "ok".into(),
            op: JsonAssertOp::Equals("1".into()),
        })
        .collect();
    fail_65.push(JsonAssertion {
        path: "data.item65".into(),
        op: JsonAssertOp::Equals("1".into()),
    });
    let f65_rec = run_with_curl(
        "fail-65",
        r#"#!/bin/sh
cfg=""; prev=""
for a in "$@"; do if [ "$prev" = "-K" ]; then cfg="$a"; fi; prev="$a"; done
out=$(grep '^output = ' "$cfg" | sed 's/^output = "//;s/"$//')
printf '{"ok":1,"data":{"item65":0}}' > "$out"
printf '200'
"#,
        HttpRequestStep {
            connection_id: Some("api".into()),
            method: "GET".into(),
            url: "/f65".into(),
            expected_statuses: vec![200],
            json_assertions: fail_65,
            ..Default::default()
        },
    )?;
    assert!(!f65_rec.passed);
    let f65_log = fs::read_to_string(f65_rec.jobs[0].steps[0].log_path.as_deref().unwrap_or(""))?;
    assert!(f65_log.contains("[FAIL] data.item65 校验失败（equals）"));

    // 12. 非 HTTP Command 步骤公开输出（如公开 URL 或含 key 的值）不得被 HTTP 规则误遮盖
    let cmd_pipe = PipelineSpec {
        id: "cmd-preserve".into(),
        name: "命令保留".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "cmd-job".into(),
            name: "cmd".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "c".into(),
                name: "cmd".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::Command(CommandStep {
                    argv: vec![
                        "sh".into(),
                        "-c".into(),
                        "printf 'public_key_name=demo_val\\ndoc_url=https://docs.example.invalid/guide?tab=overview\\n' >> \"$GITSPACE_OUTPUT\"".into(),
                    ],
                    ..Default::default()
                }),
            }],
            artifacts: Vec::new(),
        }],
    };
    let cmd_rec = execute_pipeline_run(
        make_ctx(dir.path()),
        make_env(),
        cmd_pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    assert!(cmd_rec.passed);
    assert_eq!(
        cmd_rec.jobs[0].steps[0]
            .outputs_public
            .get("public_key_name")
            .map(String::as_str),
        Some("demo_val")
    );
    assert_eq!(
        cmd_rec.jobs[0]
            .outputs_public
            .get("doc_url")
            .map(String::as_str),
        Some("https://docs.example.invalid/guide?tab=overview")
    );
    Ok(())
}
