//! `gitspace-domain::cicd` 单元测试：覆盖 DAG 校验、成环检测、断点续跑、自动布局、表达式求值与 YAML 往返。

use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn make_job(id: &str, name: &str, needs: &[&str]) -> JobSpec {
    JobSpec {
        id: id.into(),
        name: name.into(),
        enabled: true,
        stage_id: None,
        lane_id: None,
        group_key: None,
        ui_pos: None,
        needs: needs
            .iter()
            .map(|d| JobDependency {
                job_id: (*d).into(),
                trigger: DependencyTrigger::OnSuccess,
            })
            .collect(),
        repo_binding: None,
        resource_group: None,
        condition: None,
        timeout_secs: None,
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: Vec::new(),
        artifacts: Vec::new(),
    }
}

#[test]
fn dag_detects_cycles_and_prevents_new_cycle_edges() -> Result<(), DagError> {
    let jobs = vec![
        make_job("be", "后端服务", &[]),
        make_job("h5", "移动端H5", &["be"]),
        make_job("wgt", "移动端WGT", &["be"]),
        make_job("smoke", "冒烟校验", &["h5", "wgt"]),
    ];
    let analysis = validate_dag(&jobs)?;
    assert_eq!(analysis.waves.len(), 3);
    assert_eq!(analysis.waves[0], vec!["be"]);
    assert_eq!(analysis.waves[2], vec!["smoke"]);

    assert!(would_create_cycle(&jobs, "smoke", "be"));
    assert!(would_create_cycle(&jobs, "h5", "h5"));
    assert!(!would_create_cycle(&jobs, "h5", "wgt"));

    let cyclic = vec![
        make_job("a", "A", &["c"]),
        make_job("b", "B", &["a"]),
        make_job("c", "C", &["b"]),
    ];
    let err = validate_dag(&cyclic).err();
    assert!(err.is_some());
    assert!(err.is_some_and(|e| e.message.contains("循环依赖")));
    Ok(())
}

#[test]
fn prune_subgraph_and_resume_set_behave_accurately() {
    let jobs = vec![
        make_job("be", "后端", &[]),
        make_job("h5", "H5", &["be"]),
        make_job("wgt", "WGT", &["be"]),
        make_job("notify", "通知", &["h5", "wgt"]),
    ];
    let mut sel = BTreeSet::new();
    sel.insert("h5".into());
    sel.insert("notify".into());
    let (pruned, ignored) = prune_subgraph(&jobs, &sel);
    assert_eq!(pruned.len(), 2);
    assert_eq!(ignored.len(), 2);

    let prior = RunRecordV2 {
        jobs: vec![
            JobRunRecord {
                id: "be".into(),
                status: JobStatus::Passed,
                ..Default::default()
            },
            JobRunRecord {
                id: "h5".into(),
                status: JobStatus::Passed,
                ..Default::default()
            },
            JobRunRecord {
                id: "wgt".into(),
                status: JobStatus::Failed,
                ..Default::default()
            },
            JobRunRecord {
                id: "notify".into(),
                status: JobStatus::Skipped,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let resume = compute_resume_set(&jobs, &prior);
    assert!(!resume.contains("be"));
    assert!(!resume.contains("h5"));
    assert!(resume.contains("wgt"));
    assert!(resume.contains("notify"));

    // 局部运行（仅包含 be 与 wgt）续跑时，不得拉入上次未参与的 h5 与 notify。
    let partial_prior = RunRecordV2 {
        jobs: vec![
            JobRunRecord {
                id: "be".into(),
                status: JobStatus::Passed,
                ..Default::default()
            },
            JobRunRecord {
                id: "wgt".into(),
                status: JobStatus::Failed,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let partial_resume = compute_resume_set(&jobs, &partial_prior);
    assert!(!partial_resume.contains("be"));
    assert!(partial_resume.contains("wgt"));
    assert!(!partial_resume.contains("h5"));
    assert!(!partial_resume.contains("notify"));
}

#[test]
fn auto_layout_assigns_distinct_layered_positions() {
    let mut jobs = vec![
        make_job("be", "后端", &[]),
        make_job("h5", "H5", &["be"]),
        make_job("wgt", "WGT", &["be"]),
    ];
    auto_layout_pipeline(&mut jobs);
    let be = jobs[0].ui_pos.map(|p| (p.x, p.y));
    let h5 = jobs[1].ui_pos.map(|p| (p.x, p.y));
    let wgt = jobs[2].ui_pos.map(|p| (p.x, p.y));
    assert!(be.is_some() && h5.is_some() && wgt.is_some());
    assert!(h5.is_some_and(|(hx, _)| be.is_some_and(|(bx, _)| hx > bx)));
    assert_ne!(h5.map(|(_, y)| y), wgt.map(|(_, y)| y));
}

#[test]
fn auto_layout_with_stages_separates_stacked_jobs_in_same_cell() {
    let stages = vec![
        StageSpec {
            id: "build".into(),
            name: "构建".into(),
            order: 0,
            barrier: false,
        },
        StageSpec {
            id: "deploy".into(),
            name: "部署".into(),
            order: 1,
            barrier: true,
        },
    ];
    let mut j1 = make_job("svc-a-b1", "服务A构建1", &[]);
    j1.stage_id = Some("build".into());
    j1.group_key = Some("svc-a".into());
    let mut j2 = make_job("svc-a-b2", "服务A构建2", &[]);
    j2.stage_id = Some("build".into());
    j2.group_key = Some("svc-a".into());
    let mut j3 = make_job("svc-b-b1", "服务B构建", &[]);
    j3.stage_id = Some("build".into());
    j3.group_key = Some("svc-b".into());
    let mut jobs = vec![j1, j2, j3];

    auto_layout_pipeline_with_stages(&stages, &mut jobs);
    let (Some(p1), Some(p2), Some(p3)) = (jobs[0].ui_pos, jobs[1].ui_pos, jobs[2].ui_pos) else {
        panic!("expected ui_pos to be populated for all jobs");
    };
    assert!(
        (p2.y - p1.y).abs() >= 100.0,
        "同格节点纵向间距不足: p1={p1:?}, p2={p2:?}"
    );
    assert!(
        p3.y >= p2.y + 100.0,
        "下一服务行与上一行同格堆叠节点发生重叠: p2={p2:?}, p3={p3:?}"
    );
}

#[test]
fn expr_evaluates_namespaces_tracks_secrets_and_fails_closed() -> Result<(), String> {
    let mut secrets = BTreeMap::new();
    secrets.insert("API_TOKEN".into(), "tok-super-secret".into());
    let mut step_out = BTreeMap::new();
    step_out.insert("file_id".into(), "f-100".into());
    let mut ctx = ExprContext {
        env_id: "test".into(),
        secrets,
        ..Default::default()
    };
    ctx.step_outputs.insert("upload".into(), step_out);
    let res = eval_template(
        "env=${{ env.id }} id=${{ steps.upload.outputs.file_id }} auth=${{ secrets.API_TOKEN }}",
        &ctx,
    )?;
    assert_eq!(res.text, "env=test id=f-100 auth=tok-super-secret");
    assert_eq!(res.referenced_secrets, vec!["tok-super-secret"]);

    assert!(eval_template("${{ secrets.MISSING }}", &ctx).is_err());
    assert!(eval_template("${{ env.id", &ctx).is_err());
    assert!(eval_condition("'${{ env.id }}' == 'test'", &ctx)?);
    assert!(!eval_condition("'${{ env.id }}' != 'test'", &ctx)?);
    Ok(())
}

#[test]
fn yaml_roundtrip_preserves_steps_and_rejects_inline_secrets() -> Result<(), String> {
    let mut job = make_job("wgt", "移动端更新包", &[]);
    job.steps.push(StepSpec {
        id: "bump".into(),
        name: "版本升位".into(),
        enabled: false,
        phase: StepPhase::Build,
        condition: None,
        continue_on_error: false,
        timeout_secs: None,
        kind: StepKind::VersionBump(VersionBumpStep::default()),
    });
    job.steps.push(StepSpec {
        id: "upload".into(),
        name: "上传 WGT".into(),
        enabled: true,
        phase: StepPhase::Deploy,
        condition: None,
        continue_on_error: false,
        timeout_secs: None,
        kind: StepKind::HttpRequest(HttpRequestStep {
            method: "POST".into(),
            url: "/api/upload".into(),
            json_assertions: vec![JsonAssertion {
                path: "code".into(),
                op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
            }],
            extract_outputs: vec![HttpExtractOutput {
                output_key: "file_id".into(),
                json_path: "data.id".into(),
                fallback_by_env: Default::default(),
                secret: false,
            }],
            ..Default::default()
        }),
    });
    let pipeline = PipelineSpec {
        id: "mobile".into(),
        name: "移动端发版".into(),
        description: Some("示例无凭据流水线".into()),
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![job],
    };
    let yaml = export_pipeline_yaml(&pipeline);
    let parsed = import_pipeline_yaml(&yaml)?;
    assert_eq!(parsed.id, "mobile");
    assert_eq!(parsed.jobs.len(), 1);
    assert_eq!(parsed.jobs[0].steps.len(), 2);

    let bad = "id: demo\nname: Demo\npassword: plain-text-value\njobs: []\n";
    assert!(import_pipeline_yaml(bad).is_err());
    let bad_token = "id: demo\nname: Demo\ntoken: real-secret-token\njobs: []\n";
    assert!(import_pipeline_yaml(bad_token).is_err());
    let bad_bearer = "id: demo\nname: Demo\nAuthorization: Bearer real-bearer-123\njobs: []\n";
    assert!(import_pipeline_yaml(bad_bearer).is_err());
    let bad_body = "id: demo\nname: Demo\nbody_json: \"{\\\"username\\\":\\\"a\\\",\\\"password\\\":\\\"plain\\\"}\"\njobs: []\n";
    assert!(import_pipeline_yaml(bad_body).is_err());
    let ok_body = "id: demo\nname: Demo\nbody_json: \"{\\\"username\\\":\\\"${{ secrets.API_USER }}\\\",\\\"password\\\":\\\"${{ secrets.API_PASSWORD }}\\\"}\"\njobs: []\n";
    assert!(yaml::detect_inline_secret(ok_body).is_none());

    // 保留字键名与纯数字键名导出/导入往返保持无损。
    let mut headers = BTreeMap::new();
    headers.insert("on".into(), "1".into());
    headers.insert("yes".into(), "2".into());
    headers.insert("true".into(), "3".into());
    headers.insert("123".into(), "4".into());
    let mut reserved_job = make_job("hook", "Hook", &[]);
    reserved_job.steps.push(StepSpec {
        id: "req".into(),
        name: "Req".into(),
        enabled: true,
        phase: StepPhase::Deploy,
        condition: None,
        continue_on_error: false,
        timeout_secs: None,
        kind: StepKind::HttpRequest(HttpRequestStep {
            method: "POST".into(),
            url: "https://example.invalid/hook".into(),
            headers: headers.clone(),
            ..Default::default()
        }),
    });
    let reserved_pipe = PipelineSpec {
        id: "reserved".into(),
        name: "Reserved".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![reserved_job],
    };
    let reserved_yaml = export_pipeline_yaml(&reserved_pipe);
    let reserved_parsed = import_pipeline_yaml(&reserved_yaml)?;
    let parsed_headers = match &reserved_parsed.jobs[0].steps[0].kind {
        StepKind::HttpRequest(h) => &h.headers,
        _ => return Err("期望 HttpRequest 步骤".into()),
    };
    assert_eq!(parsed_headers, &headers);
    Ok(())
}

fn make_coarse_ssh_job(id: &str, name: &str, lane: &str, needs: &[&str]) -> JobSpec {
    JobSpec {
        id: id.into(),
        name: name.into(),
        enabled: true,
        stage_id: None,
        lane_id: Some(lane.into()),
        group_key: None,
        ui_pos: Some(CanvasPos { x: 48.0, y: 44.0 }),
        needs: needs
            .iter()
            .map(|d| JobDependency {
                job_id: (*d).into(),
                trigger: DependencyTrigger::OnSuccess,
            })
            .collect(),
        repo_binding: Some(RepoBinding {
            repo_rel: id.into(),
            dev_branch: None,
            remote_name: "origin".into(),
            reusable_deploy_dir: None,
            pull_before_build: None,
            dirty_policy: None,
        }),
        resource_group: Some("ssh:ssh-default".into()),
        condition: None,
        timeout_secs: None,
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![
            StepSpec {
                id: "checkout".into(),
                name: "检出".into(),
                enabled: true,
                phase: StepPhase::Preflight,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::GitCheckout(GitCheckoutStep::default()),
            },
            StepSpec {
                id: "build".into(),
                name: "构建".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::Command(CommandStep {
                    argv: vec!["echo".into(), "ok".into()],
                    ..Default::default()
                }),
            },
            StepSpec {
                id: "verify".into(),
                name: "校验".into(),
                enabled: true,
                phase: StepPhase::Verify,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::ArtifactVerify(ArtifactVerifyStep {
                    artifact_path: "dist.zip".into(),
                    artifact_name: Some("primary".into()),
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
                kind: StepKind::SshUpload(SshUploadStep {
                    connection_id: "ssh-default".into(),
                    local_path: "${{ steps.verify.artifacts.primary.path }}".into(),
                    remote_staging_name: None,
                }),
            },
            StepSpec {
                id: "deploy".into(),
                name: "部署".into(),
                enabled: true,
                phase: StepPhase::Deploy,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::SshExec(SshExecStep {
                    delivery: Default::default(),
                    connection_id: "ssh-default".into(),
                    target_key: id.into(),
                    remote_staged_path: "${{ steps.upload.outputs.remote_staged }}".into(),
                    remote_dest_path: None,
                    remote_script_override: None,
                    remote_script_args: Vec::new(),
                    fallback_local_path: None,
                    post_deploy_health_url: None,
                }),
            },
        ],
        artifacts: vec![ArtifactExportSpec {
            name: "primary".into(),
            path: "dist.zip".into(),
        }],
    }
}

#[test]
fn split_coarse_ssh_and_wgt_jobs_to_two_and_three_stages() -> Result<(), DagError> {
    let mut jobs = vec![
        make_coarse_ssh_job("be", "后端", "backend", &[]),
        make_coarse_ssh_job("fe", "前端", "frontend", &["be"]),
    ];
    assert!(can_split_job(&jobs[0], JobSplitMode::BuildUploadAndDeploy));
    assert!(can_split_job(
        &jobs[1],
        JobSplitMode::BuildUploadDeployThreeStage
    ));

    // 1. 批量 2 段拆分：生成 4 节点、3 波并行、自动解除 ssh:* 默认串行锁。
    let split_n = split_pipeline_coarse_jobs(&mut jobs, JobSplitMode::BuildUploadAndDeploy);
    assert_eq!(split_n, 2);
    assert_eq!(jobs.len(), 4);
    let analysis = validate_dag(&jobs)?;
    assert_eq!(analysis.waves.len(), 3);
    assert!(jobs.iter().all(|j| j.resource_group.is_none()));

    let fe_build = jobs
        .iter()
        .find(|j| j.id == "fe-build")
        .ok_or_else(|| DagError {
            message: "missing fe-build".into(),
        })?;
    assert!(fe_build.needs.is_empty());

    let fe_deploy = jobs
        .iter()
        .find(|j| j.id == "fe-deploy")
        .ok_or_else(|| DagError {
            message: "missing fe-deploy".into(),
        })?;
    let dep_ids: BTreeSet<&str> = fe_deploy.needs.iter().map(|d| d.job_id.as_str()).collect();
    assert!(dep_ids.contains("fe-build"));
    assert!(dep_ids.contains("be-deploy"));
    match &fe_deploy.steps[0].kind {
        StepKind::SshExec(sx) => {
            assert_eq!(
                sx.remote_staged_path,
                "${{ jobs.fe-build.outputs.remote_staged }}"
            );
            assert_eq!(
                sx.fallback_local_path.as_deref(),
                Some("${{ jobs.fe-build.artifacts.primary.path }}")
            );
        }
        _ => {
            return Err(DagError {
                message: "expected SshExec".into(),
            });
        }
    }

    // 2. 对已 2 段拆分的 fe-build 继续拆为 3 段（fe-build -> fe-upload -> fe-deploy）。
    assert!(can_split_job(
        fe_build,
        JobSplitMode::BuildUploadDeployThreeStage
    ));
    let created = split_job_in_pipeline(
        &mut jobs,
        "fe-build",
        JobSplitMode::BuildUploadDeployThreeStage,
    )?;
    assert_eq!(created, vec!["fe-build", "fe-upload"]);
    assert_eq!(jobs.len(), 5);
    let fe_deploy2 = jobs
        .iter()
        .find(|j| j.id == "fe-deploy")
        .ok_or_else(|| DagError {
            message: "missing fe-deploy".into(),
        })?;
    match &fe_deploy2.steps[0].kind {
        StepKind::SshExec(sx) => {
            assert_eq!(
                sx.remote_staged_path,
                "${{ jobs.fe-upload.outputs.remote_staged }}"
            );
            assert_eq!(
                sx.fallback_local_path.as_deref(),
                Some("${{ jobs.fe-build.artifacts.primary.path }}")
            );
        }
        _ => {
            return Err(DagError {
                message: "expected SshExec".into(),
            });
        }
    }
    let dep_ids2: BTreeSet<&str> = fe_deploy2.needs.iter().map(|d| d.job_id.as_str()).collect();
    assert!(dep_ids2.contains("fe-upload"));
    assert!(dep_ids2.contains("fe-build"));

    // 3. 验证复合 WGT 节点 2 段拆分（重写 version.name / version.code 与 artifacts 引用，保留内部 steps.auth）。
    let mut wgt_jobs = vec![JobSpec {
        id: "app-wgt".into(),
        name: "移动端 WGT".into(),
        enabled: true,
        stage_id: None,
        lane_id: Some("mobile-ota".into()),
        group_key: None,
        ui_pos: None,
        needs: vec![JobDependency {
            job_id: "be-deploy".into(),
            trigger: DependencyTrigger::OnSuccess,
        }],
        repo_binding: None,
        resource_group: Some("api:api-default".into()),
        condition: None,
        timeout_secs: None,
        retry: RetryPolicy::default(),
        continue_on_error: false,
        steps: vec![
            StepSpec {
                id: "verify".into(),
                name: "校验".into(),
                enabled: true,
                phase: StepPhase::Verify,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::ArtifactVerify(ArtifactVerifyStep {
                    artifact_path: "app.wgt".into(),
                    artifact_name: Some("wgt".into()),
                    ..Default::default()
                }),
            },
            StepSpec {
                id: "auth".into(),
                name: "登录".into(),
                enabled: true,
                phase: StepPhase::Deploy,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::HttpRequest(HttpRequestStep {
                    method: "POST".into(),
                    url: "/login".into(),
                    body_json: Some(
                        "{\"v\":\"${{ version.name }}\",\"c\":\"${{ version.code }}\",\"f\":\"${{ steps.verify.artifacts.wgt.path }}\"}".into(),
                    ),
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
                    method: "POST".into(),
                    url: "/upload".into(),
                    headers: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "Authorization".into(),
                            "Bearer ${{ steps.auth.outputs.token }}".into(),
                        );
                        m
                    },
                    ..Default::default()
                }),
            },
        ],
        artifacts: Vec::new(),
    }];
    let wgt_ids =
        split_job_in_pipeline(&mut wgt_jobs, "app-wgt", JobSplitMode::BuildUploadAndDeploy)?;
    assert_eq!(wgt_ids, vec!["app-wgt-build", "app-wgt-publish"]);
    assert!(wgt_jobs[0].needs.is_empty());
    assert!(wgt_jobs[1].resource_group.is_none());
    let serialized = serde_json::to_string(&wgt_jobs[1].steps).unwrap_or_default();
    assert!(serialized.contains("jobs.app-wgt-build.outputs.version_name"));
    assert!(serialized.contains("jobs.app-wgt-build.outputs.version_code"));
    assert!(serialized.contains("jobs.app-wgt-build.artifacts.wgt.path"));
    assert!(serialized.contains("steps.auth.outputs.token"));
    Ok(())
}

#[test]
fn smart_linked_selection_enables_producers_without_forcing_cross_service_deps() {
    let mut jobs = vec![
        make_coarse_ssh_job("be", "后端", "backend", &[]),
        make_coarse_ssh_job("fe", "前端", "frontend", &["be"]),
    ];
    let _ = split_pipeline_coarse_jobs(&mut jobs, JobSplitMode::BuildUploadAndDeploy);
    for j in &mut jobs {
        j.enabled = false;
    }

    // 勾选 fe-deploy：自动联动启用同组件上游 fe-build，但不得强行勾选跨服务顺序依赖 be-build/be-deploy。
    let linked = set_job_enabled_smart(&mut jobs, "fe-deploy", true, true);
    assert_eq!(linked, vec!["fe-build"]);
    let enabled_ids: BTreeSet<&str> = jobs
        .iter()
        .filter(|j| j.enabled)
        .map(|j| j.id.as_str())
        .collect();
    assert!(enabled_ids.contains("fe-deploy"));
    assert!(enabled_ids.contains("fe-build"));
    assert!(!enabled_ids.contains("be-build"));
    assert!(!enabled_ids.contains("be-deploy"));

    // 取消勾选 fe-deploy：联动回收闲置同组件上游 fe-build。
    let unlinked = set_job_enabled_smart(&mut jobs, "fe-deploy", false, true);
    assert_eq!(unlinked, vec!["fe-build"]);
    assert!(jobs.iter().all(|j| !j.enabled));

    // 关闭联动开关时仅切换目标节点本身。
    let manual = set_job_enabled_smart(&mut jobs, "fe-deploy", true, false);
    assert!(manual.is_empty());
    assert!(jobs.iter().any(|j| j.id == "fe-deploy" && j.enabled));
    assert!(jobs.iter().any(|j| j.id == "fe-build" && !j.enabled));

    // 按组件批量启用/禁用。
    assert_eq!(set_group_enabled(&mut jobs, "be", true), 2);
    assert!(
        jobs.iter()
            .filter(|j| j.group_key.as_deref() == Some("be"))
            .all(|j| j.enabled)
    );
}

#[test]
fn stage_barriers_compile_streaming_and_atomic_columns_and_detect_backward_cycles()
-> Result<(), DagError> {
    let stages = default_matrix_stages();
    assert_eq!(stages.len(), 4);
    assert!(!stages[0].barrier && !stages[1].barrier);
    assert!(stages[2].barrier && stages[3].barrier);

    let mk = |id: &str, stage: &str, group: &str, needs: &[&str]| -> JobSpec {
        let mut j = make_job(id, id, needs);
        j.stage_id = Some(stage.into());
        j.group_key = Some(group.into());
        j
    };
    let jobs = vec![
        mk("java-build", "build", "java", &[]),
        mk("java-upload", "upload", "java", &["java-build"]),
        mk("java-deploy", "deploy-backend", "java", &["java-upload"]),
        mk("web-build", "build", "web", &[]),
        mk("web-upload", "upload", "web", &["web-build"]),
        mk("web-deploy", "deploy-other", "web", &["web-upload"]),
        mk("app-wgt-build", "build", "app-wgt", &[]),
    ];

    // 1. 最小汇聚边编译：后端部署等待前两列全部汇聚点；其他端部署等待后端部署。
    let compiled = compile_effective_jobs(&stages, &jobs);
    let java_dep_needs: BTreeSet<&str> = compiled
        .iter()
        .find(|j| j.id == "java-deploy")
        .ok_or_else(|| DagError {
            message: "missing java-deploy".into(),
        })?
        .needs
        .iter()
        .map(|d| d.job_id.as_str())
        .collect();
    assert_eq!(
        java_dep_needs,
        ["java-upload", "web-upload", "app-wgt-build"]
            .into_iter()
            .collect()
    );
    let web_dep_needs: BTreeSet<&str> = compiled
        .iter()
        .find(|j| j.id == "web-deploy")
        .ok_or_else(|| DagError {
            message: "missing web-deploy".into(),
        })?
        .needs
        .iter()
        .map(|d| d.job_id.as_str())
        .collect();
    assert_eq!(
        web_dep_needs,
        ["web-upload", "java-deploy"].into_iter().collect()
    );
    assert_eq!(validate_pipeline_dag(&stages, &jobs)?.waves.len(), 4);

    // 2. 仅勾选单服务子图时不得引入未选中后端幽灵依赖。
    let only_web: BTreeSet<String> = ["web-build", "web-upload", "web-deploy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let (pruned, _) = prune_subgraph(&jobs, &only_web);
    let pruned_compiled = compile_effective_jobs(&stages, &pruned);
    let web_only_needs: BTreeSet<&str> = pruned_compiled
        .iter()
        .find(|j| j.id == "web-deploy")
        .ok_or_else(|| DagError {
            message: "missing web-deploy".into(),
        })?
        .needs
        .iter()
        .map(|d| d.job_id.as_str())
        .collect();
    assert_eq!(web_only_needs, ["web-upload"].into_iter().collect());

    // 3. 跨栅栏反向依赖与成环移动必须被拦截，合法移列成功。
    assert!(would_create_cycle_with_stages(
        &stages,
        &jobs,
        "web-deploy",
        "java-build"
    ));
    let mut moved = jobs.clone();
    assert!(
        move_job_to_stage(
            &stages,
            &mut moved,
            "java-build",
            Some("deploy-other".into()),
            None,
        )
        .is_err()
    );
    move_job_to_stage(
        &stages,
        &mut moved,
        "app-wgt-build",
        Some("upload".into()),
        None,
    )?;
    assert!(
        moved
            .iter()
            .any(|j| j.id == "app-wgt-build" && j.stage_id.as_deref() == Some("upload"))
    );

    // 4. 续跑集合经同步栅栏向下游传播，不重跑无关已通过上游。
    let prior = RunRecordV2 {
        jobs: vec![
            JobRunRecord {
                id: "java-build".into(),
                status: JobStatus::Passed,
                ..Default::default()
            },
            JobRunRecord {
                id: "java-upload".into(),
                status: JobStatus::Passed,
                ..Default::default()
            },
            JobRunRecord {
                id: "app-wgt-build".into(),
                status: JobStatus::Passed,
                ..Default::default()
            },
            JobRunRecord {
                id: "web-build".into(),
                status: JobStatus::Failed,
                ..Default::default()
            },
            JobRunRecord {
                id: "web-upload".into(),
                status: JobStatus::Skipped,
                ..Default::default()
            },
            JobRunRecord {
                id: "java-deploy".into(),
                status: JobStatus::Skipped,
                ..Default::default()
            },
            JobRunRecord {
                id: "web-deploy".into(),
                status: JobStatus::Skipped,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let resume = compute_resume_set_with_stages(&stages, &jobs, &prior);
    assert_eq!(
        resume,
        ["web-build", "web-upload", "java-deploy", "web-deploy"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    Ok(())
}

#[test]
fn upgrade_pipeline_to_matrix_stages_converts_coarse_and_two_stage_pipelines_losslessly()
-> Result<(), DagError> {
    // Part A：旧版 1 段复合 SSH + WGT 流水线一键升级为 4 列 3/2 段矩阵并严格幂等。
    let mut wgt_job = make_job("app-wgt", "更新包 WGT", &["be"]);
    wgt_job.lane_id = Some("mobile-ota".into());
    wgt_job.resource_group = Some("api:api-default".into());
    wgt_job.steps = vec![
        StepSpec {
            id: "verify".into(),
            name: "校验".into(),
            enabled: true,
            phase: StepPhase::Verify,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::ArtifactVerify(ArtifactVerifyStep {
                artifact_path: "app.wgt".into(),
                artifact_name: Some("wgt".into()),
                ..Default::default()
            }),
        },
        StepSpec {
            id: "auth".into(),
            name: "登录".into(),
            enabled: true,
            phase: StepPhase::Deploy,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::HttpRequest(HttpRequestStep {
                method: "POST".into(),
                url: "/login".into(),
                ..Default::default()
            }),
        },
    ];
    let mut pipe = PipelineSpec {
        id: "legacy".into(),
        name: "旧版复合".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![
            make_coarse_ssh_job("be", "后端", "backend", &[]),
            make_coarse_ssh_job("fe", "前端", "frontend", &["be"]),
            wgt_job,
        ],
    };

    let changes = upgrade_pipeline_to_matrix_stages(&mut pipe);
    assert!(changes > 0);
    assert_eq!(pipe.stages.len(), 4);
    assert_eq!(pipe.jobs.len(), 8);
    assert!(pipe.jobs.iter().all(|j| j.resource_group.is_none()));
    assert!(
        pipe.jobs
            .iter()
            .any(|j| j.id == "be-deploy" && j.stage_id.as_deref() == Some("deploy-backend"))
    );
    assert!(
        pipe.jobs
            .iter()
            .any(|j| j.id == "fe-deploy" && j.stage_id.as_deref() == Some("deploy-other"))
    );
    assert!(
        pipe.jobs
            .iter()
            .any(|j| j.id == "app-wgt-publish" && j.stage_id.as_deref() == Some("deploy-other"))
    );
    assert!(
        pipe.jobs
            .iter()
            .any(|j| j.id == "fe-upload" && j.stage_id.as_deref() == Some("upload"))
    );
    let fe_deploy = pipe
        .jobs
        .iter()
        .find(|j| j.id == "fe-deploy")
        .ok_or_else(|| DagError {
            message: "missing fe-deploy".into(),
        })?;
    assert!(!fe_deploy.needs.iter().any(|d| d.job_id == "be-deploy"));
    assert_eq!(
        validate_pipeline_dag(&pipe.stages, &pipe.jobs)?.waves.len(),
        4
    );

    // 二次调用必须严格幂等（0 改动）。
    assert_eq!(upgrade_pipeline_to_matrix_stages(&mut pipe), 0);

    // 用户新增自定义第 5 列并移入节点后再次升级，不得覆盖其自定义列归属。
    pipe.stages.push(StageSpec {
        id: "smoke".into(),
        name: "5. 冒烟校验".into(),
        order: 4,
        barrier: true,
    });
    move_job_to_stage(
        &pipe.stages,
        &mut pipe.jobs,
        "fe-deploy",
        Some("smoke".into()),
        None,
    )?;
    assert_eq!(upgrade_pipeline_to_matrix_stages(&mut pipe), 0);
    assert!(
        pipe.jobs
            .iter()
            .any(|j| j.id == "fe-deploy" && j.stage_id.as_deref() == Some("smoke"))
    );

    // Part B：已拆 2 段的流水线也可平滑升级为 4 列 3 段矩阵。
    let mut two_stage = PipelineSpec {
        id: "two".into(),
        name: "两段流水线".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![
            make_coarse_ssh_job("be", "后端", "backend", &[]),
            make_coarse_ssh_job("fe", "前端", "frontend", &["be"]),
        ],
    };
    assert_eq!(
        split_pipeline_coarse_jobs(&mut two_stage.jobs, JobSplitMode::BuildUploadAndDeploy),
        2
    );
    assert!(upgrade_pipeline_to_matrix_stages(&mut two_stage) > 0);
    assert_eq!(two_stage.stages.len(), 4);
    assert_eq!(two_stage.jobs.len(), 6);
    assert!(two_stage.jobs.iter().all(|j| j.resource_group.is_none()));
    assert_eq!(upgrade_pipeline_to_matrix_stages(&mut two_stage), 0);
    Ok(())
}

#[test]
fn step_code_badges_distinguish_http_status_business_fail_transport_shell_and_history() {
    // 1. 新版 HTTP 200 / 201 / 204 / 显式允许 409 通过 -> 绿色 HTTP xxx
    for code in [200u16, 201, 204, 409] {
        let st = StepRunRecord {
            id: "req".into(),
            name: "请求".into(),
            kind_label: "HTTP 请求".into(),
            status: StepStatus::Passed,
            http: Some(HttpStepResult {
                http_status: Some(code),
                expected_statuses: vec![code],
                assertions_passed: 2,
                assertions_total: 2,
                ..Default::default()
            }),
            exit_code: None,
            ..Default::default()
        };
        assert_eq!(st.effective_http_status(), Some(code));
        assert_eq!(
            st.code_badges(),
            vec![StepCodeBadge {
                label: format!("HTTP {code}"),
                tone: StepBadgeTone::Success,
            }]
        );
    }

    // 2. HTTP 400 / 401 / 403 / 404 / 500 未满足预期 -> 红色 HTTP xxx
    for code in [400u16, 401, 403, 404, 500] {
        let st = StepRunRecord {
            id: "req".into(),
            name: "请求".into(),
            kind_label: "HTTP 请求".into(),
            status: StepStatus::Failed,
            http: Some(HttpStepResult {
                http_status: Some(code),
                expected_statuses: vec![200],
                ..Default::default()
            }),
            exit_code: None,
            ..Default::default()
        };
        assert_eq!(
            st.code_badges(),
            vec![StepCodeBadge {
                label: format!("HTTP {code}"),
                tone: StepBadgeTone::Danger,
            }]
        );
    }

    // 3. HTTP 200 但业务校验失败 -> 中性 HTTP 200 + 红色「业务校验失败」
    let biz_fail = StepRunRecord {
        id: "detail".into(),
        name: "回查".into(),
        kind_label: "HTTP 请求".into(),
        status: StepStatus::Failed,
        http: Some(HttpStepResult {
            http_status: Some(200),
            expected_statuses: vec![200],
            assertions_passed: 4,
            assertions_total: 5,
            business_failed: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        biz_fail.code_badges(),
        vec![
            StepCodeBadge {
                label: "HTTP 200".into(),
                tone: StepBadgeTone::Neutral,
            },
            StepCodeBadge {
                label: "业务校验失败".into(),
                tone: StepBadgeTone::Danger,
            },
        ]
    );

    // 4. 无 HTTP 响应（超时 / DNS / 连接拒绝）-> 红色「无 HTTP 响应」，不伪造 HTTP 0
    let net_fail = StepRunRecord {
        id: "net".into(),
        name: "请求".into(),
        kind_label: "HTTP 请求".into(),
        status: StepStatus::Failed,
        http: Some(HttpStepResult {
            http_status: None,
            expected_statuses: vec![200],
            transport_error: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(net_fail.effective_http_status(), None);
    assert_eq!(
        net_fail.code_badges(),
        vec![StepCodeBadge {
            label: "无 HTTP 响应".into(),
            tone: StepBadgeTone::Danger,
        }]
    );

    // 5. Shell / 命令执行保留原有退出码语义
    let sh_ok = StepRunRecord {
        id: "build".into(),
        name: "构建".into(),
        kind_label: "命令执行".into(),
        status: StepStatus::Passed,
        exit_code: Some(0),
        ..Default::default()
    };
    assert_eq!(
        sh_ok.code_badges(),
        vec![StepCodeBadge {
            label: "exit 0".into(),
            tone: StepBadgeTone::Success,
        }]
    );
    let sh_fail = StepRunRecord {
        id: "build".into(),
        name: "构建".into(),
        kind_label: "命令执行".into(),
        status: StepStatus::Failed,
        exit_code: Some(127),
        ..Default::default()
    };
    assert_eq!(
        sh_fail.code_badges(),
        vec![StepCodeBadge {
            label: "exit 127".into(),
            tone: StepBadgeTone::Danger,
        }]
    );

    // 6. 历史 JSON（无 http 字段，exit_code=200）兼容渲染为绿色 HTTP 200；历史预演 0 不显示
    let legacy_json = r#"{"id":"fileconfig","name":"读取配置","kind_label":"HTTP 请求","status":"passed","elapsed_ms":440,"error":null,"log_path":null,"outputs_public":{},"exit_code":200}"#;
    let legacy: StepRunRecord = serde_json::from_str(legacy_json).unwrap_or_default();
    assert_eq!(legacy.effective_http_status(), Some(200));
    assert_eq!(
        legacy.code_badges(),
        vec![StepCodeBadge {
            label: "HTTP 200".into(),
            tone: StepBadgeTone::Success,
        }]
    );
    let legacy_dry = StepRunRecord {
        id: "dry".into(),
        kind_label: "HTTP 请求".into(),
        status: StepStatus::Passed,
        exit_code: Some(0),
        ..Default::default()
    };
    assert_eq!(legacy_dry.effective_http_status(), None);
    assert!(legacy_dry.code_badges().is_empty());

    let legacy_fail = StepRunRecord {
        id: "f".into(),
        kind_label: "HTTP 请求".into(),
        status: StepStatus::Failed,
        exit_code: Some(500),
        ..Default::default()
    };
    assert_eq!(
        legacy_fail.code_badges(),
        vec![StepCodeBadge {
            label: "HTTP 500".into(),
            tone: StepBadgeTone::Danger,
        }]
    );

    // 7. 告警总数合并 SSH 交付告警与 HTTP 兜底/重试告警（且不受样例列表截断影响）
    let with_warn = StepRunRecord {
        id: "userinfo".into(),
        kind_label: "HTTP 请求".into(),
        status: StepStatus::Passed,
        http: Some(HttpStepResult {
            http_status: Some(200),
            warnings: vec!["使用环境默认值".into()],
            total_warnings: 20,
            ..Default::default()
        }),
        delivery: Some(DeliveryReceipt {
            warnings: vec!["清理警告".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(with_warn.warning_count(), 21);
}
