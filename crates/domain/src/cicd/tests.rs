//! `gitspace-domain::cicd` 单元测试：覆盖 DAG 校验、成环检测、断点续跑、自动布局、表达式求值与 YAML 往返。

use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn make_job(id: &str, name: &str, needs: &[&str]) -> JobSpec {
    JobSpec {
        id: id.into(),
        name: name.into(),
        enabled: true,
        lane_id: None,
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
