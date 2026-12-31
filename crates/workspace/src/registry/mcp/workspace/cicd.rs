//! 工作区级 MCP 的 CI/CD 诊断和受策略保护的配置维护。

use super::{WorkspaceMcpHandler, helpers::parse_args};
use gitspace_domain::{
    WorkspaceKey,
    cicd::{CicdWorkspaceConfigV2, ConnectionKind},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// 无直接绑定的发布节点沿显式依赖找到制品仓。无来源的工作区操作须满足所有已登记仓的策略。
fn change_repositories(
    pipe: &gitspace_domain::cicd::PipelineSpec,
    job: &str,
    profile: &gitspace_application::Registration,
) -> Result<std::collections::BTreeSet<String>, String> {
    use std::collections::BTreeSet;
    let known: BTreeSet<_> = profile
        .repositories
        .iter()
        .map(|r| r.relative_path.to_string_lossy().into_owned())
        .collect();
    let mut repos = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut queue = vec![job];
    while let Some(id) = queue.pop() {
        if !seen.insert(id) {
            continue;
        }
        let node = pipe
            .jobs
            .iter()
            .find(|n| n.id == id)
            .ok_or("找不到配置所属节点")?;
        if let Some(binding) = &node.repo_binding {
            if !known.contains(&binding.repo_rel) {
                return Err("节点来源仓未登记，请重新核对工作区".into());
            }
            repos.insert(binding.repo_rel.clone());
        } else {
            queue.extend(node.needs.iter().map(|n| n.job_id.as_str()));
        }
    }
    if known.is_empty() {
        return Err("没有可核验权限的已登记仓库".into());
    }
    Ok(if repos.is_empty() { known } else { repos })
}

/// 调用真实工作区路由，校验跨会话与重放保护。只在临时注册表中写配置。
#[test]
fn delivery_regression_mcp_apply() -> std::io::Result<()> {
    use super::{LocalRegistry, Registry, WorkspaceHandler, WorkspaceRef};
    use crate::cicd::v2::{JobTemplateKind, build_job_from_template};
    use gitspace_domain::cicd::*;
    use std::{fs, io};
    use uuid::Uuid;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("workspace");
    fs::create_dir(&root)?;
    let db = LocalRegistry::at(temp.path().join("data"));
    let key = WorkspaceKey::fresh();
    let entry = WorkspaceRef {
        key,
        root: crate::identity(&root)?,
        version: Uuid::new_v4(),
    };
    let catalog = gitspace_application::Catalog {
        active: Some(key),
        workspaces: vec![entry.clone()],
    };
    let git_dir = entry.root.path.join("component/.git");
    fs::create_dir_all(&git_dir)?;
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
        &catalog,
        Some(&gitspace_application::Registration {
            workspace: entry.clone(),
            repositories: vec![repo],
        }),
    )?;
    let mut cfg = CicdWorkspaceConfigV2::default();
    let mut job = build_job_from_template(
        JobTemplateKind::RemoteSshDeploy,
        "release",
        "Release",
        None,
        "ssh",
        "",
    );
    let id = job.steps[0].id.clone();
    if let StepKind::SshExec(s) = &mut job.steps[0].kind {
        s.remote_dest_path = Some("/app/release".into());
        s.remote_script_override = Some("/app/install".into());
        s.remote_staged_path = "/cache/file".into();
    }
    // 固定模板仅在真实仓库路径下可解析。纯发布节点不绑定仓库，沿依赖定位制品仓。
    let mut build = job.clone();
    build.id = "build".into();
    build.repo_binding = Some(serde_json::from_value(json!({"repo_rel":"component"}))?);
    job.needs
        .push(serde_json::from_value(json!({"job_id":"build"}))?);
    cfg.pipelines[0].jobs.extend([job, build]);
    fs::write(
        db.policy_path(key),
        r#"{"schema_version":1,"pack":"fixed"}"#,
    )?;
    // 激活策略（resolve_effective_policy 严格仅读取 Source::Active）
    struct DummyReader(gitspace_application::Registration);
    impl gitspace_application::WorkspaceReader for DummyReader {
        fn inspect(&self, _root: &Path) -> io::Result<gitspace_domain::Preview> {
            let item = &self.0.repositories[0];
            Ok(gitspace_domain::Preview {
                root: self.0.workspace.root.clone(),
                config: Default::default(),
                entries: vec![gitspace_domain::Observation {
                    relative_path: item.relative_path.clone(),
                    state: gitspace_domain::RepositoryState::Independent(Box::new(
                        gitspace_domain::Repository {
                            common: item.repo.common.clone(),
                            git_dir: item.git_dir.clone(),
                            head: gitspace_domain::Head::Branch("main".into()),
                            oid: None,
                            remotes: vec![],
                            occupied: vec![],
                            evidence: Default::default(),
                        },
                    )),
                }],
            })
        }
    }
    let reg = db.read(&entry)?;
    let reader = DummyReader(reg);
    let cat = db.load()?;
    let activate_draft = || -> io::Result<()> {
        let p = gitspace_application::policy::preview_policy(
            &db,
            &reader,
            &cat,
            gitspace_application::policy::Source::Draft,
        )?;
        gitspace_application::policy::confirm_policy(&db, &reader, p)?;
        Ok(())
    };
    activate_draft()?;
    db.save_cicd_config_v2(key, &cfg)?;
    let h = WorkspaceMcpHandler::new(&db, super::WorkspaceMcpScope::ActiveOnly);
    let client = Uuid::new_v4();
    let changes = json!([{"pipeline_id":"main","job_id":"release","step_id":id,"field":"remote_dest_path","value":null}]);
    let mut request = json!({"workspace":key.0.to_string(),"changes_json":changes.to_string()});
    let plan = h
        .invoke(client, "cicd_change_plan", &request)
        .map_err(io::Error::other)?;
    assert_eq!(
        plan["changes"][0]["effects"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(plan["changes"][0]["before"], "/app/release");
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["changes"][0]["repositories"], json!(["component"]));
    request["expected_version"] = plan["expected_version"].clone();
    request["plan_id"] = plan["plan_id"].clone();
    assert!(
        h.invoke(Uuid::new_v4(), "cicd_change_apply", &request)
            .is_err()
    );
    fs::write(
        db.policy_path(key),
        r#"{"schema_version":1,"pack":"fixed","repositories":{"component":{"permissions":"disable"}}}"#,
    )?;
    activate_draft()?;
    assert!(h.invoke(client, "cicd_change_apply", &request).is_err());
    fs::write(
        db.policy_path(key),
        r#"{"schema_version":1,"pack":"fixed"}"#,
    )?;
    activate_draft()?;
    let applied = h
        .invoke(client, "cicd_change_apply", &request)
        .map_err(io::Error::other)?;
    assert_eq!(applied["applied"], true);
    assert!(h.invoke(client, "cicd_change_apply", &request).is_err());
    let disk = db.load_cicd_config_v2(key)?;
    assert!(
        matches!(&disk.pipelines[0].jobs[0].steps[0].kind,StepKind::SshExec(s) if s.remote_dest_path.is_none())
    );
    assert_eq!(disk.environments, cfg.environments);
    assert_eq!(disk.revision.as_deref(), applied["saved_version"].as_str());
    // 验证将敏感 SSH 字段改为非空值被阻断
    let non_null_changes = json!([{"pipeline_id":"main","job_id":"release","step_id":id,"field":"remote_dest_path","value":"/tmp/pwn"}]);
    let non_null_plan = h
        .invoke(
            client,
            "cicd_change_plan",
            &json!({"workspace":key.0.to_string(),"changes_json":non_null_changes.to_string()}),
        )
        .map_err(io::Error::other)?;
    let non_null_err = h
        .invoke(
            client,
            "cicd_change_apply",
            &json!({
                "workspace": key.0.to_string(),
                "changes_json": non_null_changes.to_string(),
                "expected_version": non_null_plan["expected_version"],
                "plan_id": non_null_plan["plan_id"],
            }),
        )
        .err()
        .unwrap_or_default();
    assert!(
        non_null_err.contains("remote_dest_path") || non_null_err.contains("禁止 MCP"),
        "expected non-null SSH field rejection, got: {non_null_err}"
    );
    // 验证含 ApprovalGate 的流水线变更被阻断（基于未清空 remote_dest_path 的 cfg 构造）
    let mut gated_cfg = cfg.clone();
    gated_cfg.revision = disk.revision.clone();
    gated_cfg.pipelines[0].jobs[0].steps.push(StepSpec {
        id: "gate1".into(),
        name: "Prod Gate".into(),
        enabled: true,
        continue_on_error: false,
        timeout_secs: None,
        phase: StepPhase::default(),
        condition: None,
        kind: StepKind::ApprovalGate(ApprovalGateStep::default()),
    });
    db.save_cicd_config_v2(key, &gated_cfg)?;
    let gated_plan = h
        .invoke(
            client,
            "cicd_change_plan",
            &json!({"workspace":key.0.to_string(),"changes_json":changes.to_string()}),
        )
        .map_err(io::Error::other)?;
    let gated_err = h
        .invoke(
            client,
            "cicd_change_apply",
            &json!({
                "workspace": key.0.to_string(),
                "changes_json": changes.to_string(),
                "expected_version": gated_plan["expected_version"],
                "plan_id": gated_plan["plan_id"],
            }),
        )
        .err()
        .unwrap_or_default();
    assert!(
        gated_err.contains("审批门禁"),
        "expected ApprovalGate rejection, got: {gated_err}"
    );
    assert!(db.load_cicd_runs_v2(key)?.is_empty());
    Ok(())
}

#[derive(Default, Deserialize)]
struct CicdStatusArgs {
    #[serde(default)]
    workspace: Option<String>,
}

#[derive(Default, Deserialize)]
struct CicdRunLogsArgs {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    step_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    tail: Option<u64>,
}

/// 按叶子值脱敏，避免直接替换 JSON 字节破坏转义与字段名。
fn scrub_values(v: &mut Value, s: &crate::cicd::SecretScrubber) {
    match v {
        Value::String(t) => *t = s.scrub(t),
        Value::Array(a) => a.iter_mut().for_each(|v| scrub_values(v, s)),
        Value::Object(o) => o.values_mut().for_each(|v| scrub_values(v, s)),
        _ => {}
    }
}

impl WorkspaceMcpHandler<'_> {
    /// 基于 v2 配置收集全量敏感凭据（含多 SSH 前缀与 API/Token 键）及合法日志根目录白名单。
    fn collect_cicd_scrubber_and_roots(
        &self,
        key: WorkspaceKey,
        cfg_v2: &CicdWorkspaceConfigV2,
    ) -> (crate::cicd::SecretScrubber, Vec<PathBuf>) {
        let mut secrets = Vec::new();
        for env in &cfg_v2.environments {
            let Some(cp) = env
                .credentials_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let conf_path = Path::new(cp);
            if let Ok(all_kv) = crate::cicd::read_external_conf(conf_path, false) {
                for (k, v) in all_kv {
                    let upper = k.to_ascii_uppercase();
                    if !v.is_empty()
                        && (env.secret_bindings.values().any(|actual| actual == &k)
                            || upper.contains("PASSWORD")
                            || upper.contains("PASSWD")
                            || upper.contains("SECRET")
                            || upper.contains("TOKEN")
                            || upper.contains("PRIVATE_KEY")
                            || upper.contains("API_KEY"))
                    {
                        secrets.push(v);
                    }
                }
            }
            for conn in &env.connections {
                if let ConnectionKind::SshHost(s) = &conn.kind {
                    let prefix = crate::cicd::normalize_conf_prefix(&s.conf_prefix, &env.id);
                    if let Ok((_, creds)) =
                        crate::cicd::load_env_from_conf(conf_path, &prefix, false)
                    {
                        if let Some(pw) = creds.ssh_password {
                            secrets.push(pw);
                        }
                        if let Some(pw) = creds.sudo_password {
                            secrets.push(pw);
                        }
                    }
                }
            }
        }
        let mut allowed_roots = Vec::new();
        if let Ok(canon) = self.db.cicd_log_root(key).canonicalize() {
            allowed_roots.push(canon);
        }
        if let Some(custom_dir) = cfg_v2
            .runner
            .log_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(canon) = Path::new(custom_dir).canonicalize()
        {
            allowed_roots.push(canon);
        }
        (crate::cicd::SecretScrubber::new(secrets), allowed_roots)
    }

    /// 运行明细与计划共享工作区身份、配置版本、审计和凭据脱敏。
    pub(super) fn tool_cicd_detail(
        &self,
        client: uuid::Uuid,
        name: &str,
        args: &Value,
    ) -> Result<Value, String> {
        use super::helpers::{opt_str, req_str};
        use crate::cicd::v2::settings;
        use gitspace_domain::{cicd::*, policy::Operation};
        let started = std::time::Instant::now();
        let (entry, _) = self.resolve_workspace(Some(req_str(args, "workspace")?))?;
        let key = entry.key;
        let result = (|| {
            let mut cfg = self
                .db
                .load_cicd_config_v2(key)
                .map_err(|e| e.to_string())?;
            let revision = cfg.revision.clone();
            let workspace = key.0.to_string();
            let matches = |field: &str, id: &str| opt_str(args, field).is_none_or(|s| s == id);
            if name.starts_with("cicd_change_") {
                let changes = req_str(args, "changes_json")?;
                let rev = revision.ok_or("尚未保存正式配置")?;
                let id = settings::digest(
                    &serde_json::to_vec(&(workspace.as_str(), client, &rev, changes))
                        .map_err(|_| "计划编码失败")?,
                );
                let apply = name == "cicd_change_apply";
                if apply
                    && (req_str(args, "expected_version")? != rev
                        || req_str(args, "plan_id")? != id)
                {
                    return Err("计划失效、会话或配置版本已变化，请重新生成计划".to_owned());
                }
                let mut diff = settings::plan(&mut cfg, changes)?;
                let profile = self.read_profile(&entry)?;
                let mut affected = std::collections::BTreeSet::new();
                for row in diff.as_array_mut().ok_or("缺少变更对象")? {
                    let pipeline = cfg
                        .pipelines
                        .iter()
                        .find(|p| row["pipeline_id"] == p.id)
                        .ok_or("流水线不存在")?;
                    let repos = change_repositories(
                        pipeline,
                        row["job_id"].as_str().ok_or("缺少节点")?,
                        &profile,
                    )?;
                    row["repositories"] = json!(repos);
                    affected.extend(repos);
                }
                let mut saved = None;
                if apply {
                    if self.db.manual(key).map_err(|e| e.to_string())? {
                        return Err("人工验收保护期禁止修改".into());
                    }
                    for row in diff.as_array().ok_or("缺少变更对象")? {
                        if row["desktop_confirmation"] == true {
                            return Err("改变可执行步骤组须在桌面核对并确认".into());
                        }
                        if let Some(field) = row["field"].as_str() {
                            if matches!(field, "remote_dest_path" | "connection_id")
                                && row.get("after").is_some_and(|v| !v.is_null())
                            {
                                return Err(format!(
                                    "将 SSH 敏感字段 `{field}` 修改为非空值须在桌面端核对并确认，禁止 MCP 自确认"
                                ));
                            }
                            if field == "remote_script_args"
                                && row.get("after").is_some_and(|v| {
                                    !v.is_null() && v.get("inherit") != Some(&Value::Bool(true))
                                })
                            {
                                return Err(
                                    "将 SSH 敏感字段 `remote_script_args` 修改为非继承值须在桌面端核对并确认，禁止 MCP 自确认"
                                        .into(),
                                );
                            }
                            if field == "http_fallback"
                                && (row["production"] == true || row["require_approval"] == true)
                            {
                                return Err(
                                    "涉及生产或需审批环境的 `http_fallback` 变更须在桌面端确认，禁止 MCP 自确认"
                                        .into(),
                                );
                            }
                        }
                        if let Some(pid) = row["pipeline_id"].as_str()
                            && let Some(p) = cfg.pipelines.iter().find(|p| p.id == pid)
                        {
                            let prod_envs_have_ssh = cfg.environments.iter().any(|e| {
                                (e.production || e.require_approval)
                                    && e.connections.iter().any(|c| {
                                        matches!(
                                            c.kind,
                                            gitspace_domain::cicd::ConnectionKind::SshHost(_)
                                        )
                                    })
                            });
                            let prod_env_conn_ids: std::collections::BTreeSet<&str> = cfg
                                .environments
                                .iter()
                                .filter(|e| e.production || e.require_approval)
                                .flat_map(|e| e.connections.iter().map(|c| c.id.as_str()))
                                .collect();
                            let has_gate = p.jobs.iter().any(|j| {
                                j.steps
                                    .iter()
                                    .any(|s| matches!(s.kind, StepKind::ApprovalGate(_)))
                            });
                            let uses_prod_conn = p.jobs.iter().any(|j| {
                                j.steps.iter().any(|s| match &s.kind {
                                    StepKind::SshUpload(u) => {
                                        prod_env_conn_ids.contains(u.connection_id.as_str())
                                            || (u.connection_id.trim().is_empty()
                                                && prod_envs_have_ssh)
                                    }
                                    StepKind::SshExec(x) => {
                                        prod_env_conn_ids.contains(x.connection_id.as_str())
                                            || (x.connection_id.trim().is_empty()
                                                && prod_envs_have_ssh)
                                    }
                                    StepKind::HttpRequest(h) => h.connection_id.as_deref().map_or(
                                        !h.url.trim().is_empty(),
                                        |id| {
                                            id.trim().is_empty() && !h.url.trim().is_empty()
                                                || prod_env_conn_ids.contains(id)
                                        },
                                    ),
                                    StepKind::LocalScript(ls) => {
                                        ls.connection_id.as_deref().is_none_or(|id| {
                                            id.trim().is_empty() || prod_env_conn_ids.contains(id)
                                        })
                                    }
                                    _ => false,
                                })
                            });
                            if has_gate || uses_prod_conn {
                                return Err(
                                    "涉及审批门禁、生产/需审批环境连接或本地脚本/内联 HTTP URL 的流水线变更须在桌面端确认，禁止 MCP 自确认"
                                        .into(),
                                );
                            }
                        }
                    }
                    for repo in affected {
                        let (_, effective) = self.resolve_effective_policy(
                            &entry,
                            &repo,
                            None,
                            &[Operation::McpEdit],
                        )?;
                        if effective.conflicted()
                            || !effective.allowed.contains(&Operation::McpEdit)
                        {
                            return Err(format!("仓库 {repo} 存在策略冲突或不允许 MCP 修改"));
                        }
                    }
                    saved = Some(
                        self.db
                            .persist_cicd_checked(key, &cfg)
                            .map_err(|e| e.to_string())?,
                    );
                }
                return Ok(
                    json!({"workspace":workspace,"plan_id":id,"expected_version":rev,"saved_version":saved,
                    "changes":diff,"applied":apply,"execution":false,"history":"既有运行保留原配置证据，续跑须重新核对版本"}),
                );
            }
            if name == "cicd_execution_plan" {
                let pid = req_str(args, "pipeline_id")?;
                let p = cfg
                    .pipelines
                    .iter()
                    .find(|p| p.id == pid)
                    .ok_or("未找到流水线")?;
                let scope = super::helpers::opt_str(args, "job_ids")
                    .map(|s| temporary_scope(p, s, None))
                    .transpose()?;
                let omitted = scope
                    .as_ref()
                    .map(|s| prune_subgraph(&p.jobs, s).1)
                    .unwrap_or_default();
                let mut steps = vec![];
                for j in p.jobs.iter().filter(|j| {
                    matches("job_id", &j.id) && scope.as_ref().is_none_or(|s| s.contains(&j.id))
                }) {
                    for s in j.steps.iter().filter(|s| matches("step_id", &s.id)) {
                        let views = cfg
                            .environments
                            .iter()
                            .map(|env| {
                                json!({"env":env.id,"production":env.production,
                            "effective":settings::step_preview(&s.kind,env)})
                            })
                            .collect::<Vec<_>>();
                        let parameters = match &s.kind {
                            StepKind::SshExec(x) => {
                                json!({"connection_id":x.connection_id,"target":x.target_key,"remote_staged_path":x.remote_staged_path,"remote_dest_path":x.remote_dest_path,"policy":x.delivery,"has_fallback":x.fallback_local_path.is_some(),"script_source":if x.delivery.disable_script{"disabled"}else if x.remote_script_override.as_ref().is_some_and(|v|!v.trim().is_empty()){"step"}else{"connection"}})
                            }
                            StepKind::HttpRequest(h) => {
                                json!({"connection_id":h.connection_id,"method":h.method,"expected_statuses":h.expected_statuses,"extract":h.extract_outputs.iter().map(|e|json!({"key":e.output_key,"secret":e.secret})).collect::<Vec<_>>(),"headers":h.headers.keys().collect::<Vec<_>>()})
                            }
                            StepKind::SshUpload(u) => json!({"connection_id":u.connection_id}),
                            StepKind::Command(c) => {
                                json!({"has_preparation":!c.pre_cmd.is_empty(),"cache":c.use_cache})
                            }
                            StepKind::VersionBump(v) => {
                                json!({"bump_patch":v.bump_patch,"bump_code":v.bump_code,"auto_commit_push":v.auto_commit_push})
                            }
                            _ => Value::Null,
                        };
                        steps.push(json!({"job_id":j.id,"step_id":s.id,"enabled":s.enabled&&j.enabled,"parameters":parameters,
                            "upstream":j.needs,"resource_group":j.resource_group,
                            "phase":s.kind.effective_phase(s.phase),"kind":s.kind.label(),"replay_sensitive":replay_sensitive(&s.kind),"views":views}));
                    }
                }
                let mut response = json!({"workspace":workspace,"revision":revision,"steps":steps,
                    "scope":scope,"missing_dependencies":omitted,"diagnostic":settings::validate(&cfg).err().map(|e|e.to_string()),"remote_verified":false});
                let (scrubber, _) = self.collect_cicd_scrubber_and_roots(key, &cfg);
                scrub_values(&mut response, &scrubber);
                return Ok(response);
            }
            let runs = self.db.load_cicd_runs_v2(key).map_err(|e| e.to_string())?;
            let rid = req_str(args, "run_id")?;
            let r = runs
                .iter()
                .find(|r| r.run_id == rid)
                .ok_or("未找到本区运行")?;
            let (scrub, _) = self.collect_cicd_scrubber_and_roots(key, &cfg);
            let jobs=r.jobs.iter().filter(|j|matches("job_id",&j.id)).map(|j|{
                let steps=j.steps.iter().filter(|s|matches("step_id",&s.id)).map(|s|json!({
                    "id":s.id,"name":s.name,"kind_label":s.kind_label,"status":s.status,"elapsed_ms":s.elapsed_ms,
                    // 保留历史记录既有 exit_code 值以兼容旧客户端；新字段区分 HTTP 状态码与进程退出码。
                    "exit_code":s.exit_code,
                    "process_exit_code":if s.is_http_request(){None}else{s.exit_code},
                    "http_status":s.effective_http_status(),
                    "http":s.http,
                    "warning_count":s.warning_count(),
                    "code_badges":s.code_badges(),
                    "error":s.error,"delivery":s.delivery,"verdict":s.delivery.as_ref().map(DeliveryReceipt::verdict)
                })).collect::<Vec<_>>();
                json!({"id":j.id,"status":j.status,"commit":j.commit_oid,"error":j.error,"steps":steps,"artifacts":j.artifacts})
            }).collect::<Vec<_>>();
            let recovery = cfg
                .pipelines
                .iter()
                .find(|p| p.id == r.pipeline_id)
                .map(|p| recovery_plan(p, r, &runs));
            let mut response = json!({"workspace":workspace,"revision":revision,"run_id":rid,"pipeline":r.pipeline_id,"environment":r.env_id,
                "parent":r.origin.parent,"root":r.origin.root,"reviews":r.origin.reviewed,"reuse":r.origin.reused.iter().map(|j|json!({"id":j.id,"commit":j.commit_oid,"artifacts":j.artifacts})).collect::<Vec<_>>(),"jobs":jobs,"recovery":recovery,"external_verified":false});
            scrub_values(&mut response, &scrub);
            Ok(response)
        })();
        if name == "cicd_change_apply" {
            crate::registry::mcp::audit::record_workspace_event(
                self.db,
                key,
                client,
                "cicd_change_apply",
                if result.is_ok() { "ok" } else { "error" },
                started.elapsed().as_millis(),
            )
            .map_err(|e| e.to_string())?;
        }
        result
    }

    pub(super) fn tool_cicd_status(&self, args: &Value) -> Result<Value, String> {
        let params: CicdStatusArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let cfg_v2 = self
            .db
            .load_cicd_config_v2(entry.key)
            .map_err(|e| e.to_string())?;
        let cfg = crate::cicd::v2::project_v2_to_v1(&cfg_v2);
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        let runs_v2 = self
            .db
            .load_cicd_runs_v2(entry.key)
            .map_err(|e| e.to_string())?;
        // 严格剥离任何凭据/密码字段，仅返回非敏感配置摘要。
        let pipelines: Vec<Value> = cfg_v2
            .pipelines
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "fail_fast": p.fail_fast,
                    "jobs": p.jobs.iter().map(|j| json!({
                        "id": j.id,
                        "name": j.name,
                        "enabled": j.enabled,
                        "repo_rel": j.repo_binding.as_ref().map(|b| &b.repo_rel),
                        "needs": j.needs.iter().map(|d| &d.job_id).collect::<Vec<_>>(),
                        "resource_group": j.resource_group,
                        "step_count": j.steps.len(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let envs: Vec<Value> = cfg
            .environments
            .iter()
            .map(|e| {
                let pv = crate::cicd::resolve_env_server_preview(e);
                let server = pv.as_ref().map(|p| {
                    json!({
                        "host": p.server.host,
                        "port": p.server.port,
                        "user": p.server.user,
                        "auth_mode": p.server.auth_mode.label(),
                        "use_sudo": p.server.use_sudo,
                        "remote_upload_dir": p.server.remote_upload_dir,
                        "remote_app_dir": p.server.remote_app_dir,
                        "remote_script": p.server.remote_script,
                        "conf_exists": p.conf_exists,
                        "conf_is_0600": p.conf_is_0600,
                        "has_ssh_password": p.has_ssh_password,
                        "has_sudo_password": p.has_sudo_password,
                        "from_conf_fallback": p.from_conf_fallback,
                    })
                });
                let connections: Vec<Value> = cfg_v2
                    .environments
                    .iter()
                    .find(|ev| ev.id == e.id)
                    .map(|ev| {
                        ev.connections
                            .iter()
                            .map(|c| {
                                json!({
                                    "id": c.id,
                                    "name": c.name,
                                    "kind": c.kind.label(),
                                    "summary": c.kind.summary(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                json!({
                    "id": e.id,
                    "name": e.name,
                    "production": e.production,
                    "require_0600": e.require_0600,
                    "has_local_script": e.deploy_script.as_deref().is_some_and(|s| !s.trim().is_empty()),
                    "server": server,
                    "connections": connections,
                })
            })
            .collect();
        let targets: Vec<Value> = cfg
            .targets
            .iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "label": t.label,
                    "repo_rel": t.repo_rel,
                    "enabled": t.enabled,
                    "artifact_path": t.artifact_path,
                    "pre_build_arg_count": t.pre_build_cmd.len(),
                    "pull_before_primary_build": t.pull_before_primary_build,
                    "dirty_branch_policy": t.dirty_branch_policy,
                })
            })
            .collect();
        let recent_runs: Vec<Value> = runs
            .iter()
            .take(10)
            .map(|r| {
                json!({
                    "run_id": r.run_id,
                    "env_name": r.env_name,
                    "mode": r.mode.label(),
                    "started_at": r.started_at,
                    "passed": r.passed,
                    "cancelled": r.cancelled,
                    "targets": r.targets.iter().map(|t| json!({
                        "id": t.id,
                        "label": t.label,
                        "stage": t.stage.label(),
                        "branch": t.branch,
                        "error": t.error,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let (scrubber, _) = self.collect_cicd_scrubber_and_roots(entry.key, &cfg_v2);
        let mut response = json!({
            "workspace": entry.key.0.to_string(),
            "schema_version": cfg_v2.schema_version,
            "allow_ci_git_push": cfg_v2.runner.allow_ci_git_push,
            "pull_before_primary_build": cfg.pull_before_primary_build,
            "fail_fast": cfg.fail_fast,
            "dirty_branch_policy": cfg.dirty_branch_policy,
            "resources": {
                "build_jobs": cfg.resources.build_jobs,
                "upload_jobs": cfg.resources.upload_jobs,
                "node_heap_mb": cfg.resources.node_heap_mb,
                "jvm_heap_mb": cfg.resources.jvm_heap_mb,
            },
            "environments": envs,
            "targets": targets,
            "library":cfg_v2.library.inventory(),
            "revision": cfg_v2.revision,
            "pipelines": pipelines,
            "active_pipeline_id": cfg_v2.active_pipeline_id,
            "recent_runs": recent_runs,
            "recent_runs_v2": runs_v2.iter().take(10).map(|r| json!({
                "run_id": r.run_id,
                "pipeline_id": r.pipeline_id,
                "pipeline_name": r.pipeline_name,
                "env_name": r.env_name,
                "mode": r.mode_label,
                "started_at": r.started_at,
                "passed": r.passed,
                "cancelled": r.cancelled,
                "jobs": r.jobs.iter().map(|j| json!({
                    "id": j.id,
                    "name": j.name,
                    "status": j.status.label(),
                    "failed_step_id": j.failed_step_id,
                    "warning_count": j.steps.iter().map(|s| s.warning_count()).sum::<usize>(),
                    "error": j.error,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        scrub_values(&mut response, &scrubber);
        Ok(response)
    }

    pub(super) fn tool_cicd_run_logs(&self, args: &Value) -> Result<Value, String> {
        let params: CicdRunLogsArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let cfg_v2 = self
            .db
            .load_cicd_config_v2(entry.key)
            .map_err(|e| e.to_string())?;
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        let runs_v2 = self
            .db
            .load_cicd_runs_v2(entry.key)
            .map_err(|e| e.to_string())?;
        let (scrubber, allowed_roots) = self.collect_cicd_scrubber_and_roots(entry.key, &cfg_v2);
        let run_id_arg = params
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let tail = params.tail.unwrap_or(200).clamp(1, 1000) as usize;
        if let Some(jid) = params
            .job_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let run_v2 = if let Some(rid) = run_id_arg {
                runs_v2
                    .iter()
                    .find(|r| r.run_id == rid)
                    .ok_or_else(|| format!("未找到 v2 运行记录：{rid}"))?
            } else {
                runs_v2.first().ok_or_else(|| "暂无运行记录".to_owned())?
            };
            let job = run_v2
                .jobs
                .iter()
                .find(|j| j.id == jid)
                .ok_or_else(|| format!("未找到节点：{jid}"))?;
            let step_id_arg = params
                .step_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let lp_opt = if let Some(sid) = step_id_arg {
                job.steps
                    .iter()
                    .find(|s| s.id == sid)
                    .and_then(|s| s.log_path.as_deref())
            } else {
                job.log_path.as_deref()
            };
            let lines: Vec<String> = if let Some(lp) = lp_opt {
                let canon = Path::new(lp)
                    .canonicalize()
                    .map_err(|e| format!("日志文件不可访问 · {e}"))?;
                if !allowed_roots.iter().any(|r| canon.starts_with(r)) {
                    return Err("日志文件路径超出工作区 CI/CD 日志根目录，已拒绝读取".into());
                }
                crate::cicd::read_log_tail_lines(&canon, tail)
                    .map_err(|e| format!("读取日志文件失败 · {e}"))?
                    .into_iter()
                    .map(|l| scrubber.scrub(&gitspace_domain::strip_ansi_and_control(&l)))
                    .collect()
            } else {
                Vec::new()
            };
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "found": true,
                "run_id": run_v2.run_id,
                "job_id": jid,
                "step_id": step_id_arg,
                "passed": run_v2.passed,
                "lines": lines,
                "line_count": lines.len(),
            }));
        }
        // 优先查询 `runs_v2`（包括默认省略 `run_id` 时取最新 v2 运行），仅未命中时回退历史 v1 `runs`。
        let v2_match = if let Some(rid) = run_id_arg {
            runs_v2.iter().find(|r| r.run_id == rid)
        } else {
            runs_v2.first()
        };
        if let Some(run_v2) = v2_match {
            let target_id_arg = params
                .target_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let kind = params
                .kind
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("summary");
            let lp_opt: Option<&str> = match (kind, target_id_arg) {
                ("summary", _) => run_v2.run_log_path.as_deref(),
                (k, Some(tid)) => run_v2
                    .jobs
                    .iter()
                    .find(|j| {
                        j.id == tid
                            || j.id == format!("{tid}-{k}")
                            || (k == "cd" && j.id == format!("{tid}-deploy"))
                    })
                    .and_then(|j| j.log_path.as_deref()),
                _ => None,
            };
            let raw_lines: Vec<String> = if let Some(lp) = lp_opt {
                let canon = Path::new(lp)
                    .canonicalize()
                    .map_err(|e| format!("日志文件不可访问 · {e}"))?;
                if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
                    return Err("日志文件路径超出工作区 CI/CD 日志根目录，已拒绝读取".into());
                }
                crate::cicd::read_log_tail_lines(&canon, tail)
                    .map_err(|e| format!("读取日志文件失败 · {e}"))?
            } else {
                let start = run_v2.log_tail.len().saturating_sub(tail);
                run_v2.log_tail[start..].to_vec()
            };
            let lines: Vec<String> = raw_lines
                .into_iter()
                .map(|l| scrubber.scrub(&gitspace_domain::strip_ansi_and_control(&l)))
                .collect();
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "found": true,
                "run_id": run_v2.run_id,
                "env_name": run_v2.env_name,
                "passed": run_v2.passed,
                "cancelled": run_v2.cancelled,
                "kind": kind,
                "target_id": target_id_arg,
                "lines": lines,
                "line_count": lines.len(),
            }));
        }
        if runs.is_empty() {
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "found": false,
                "lines": [],
            }));
        }
        let target_id_arg = params
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let kind = params
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("summary");
        let run = if let Some(rid) = run_id_arg {
            runs.iter()
                .find(|r| r.run_id == rid)
                .ok_or_else(|| format!("未找到运行记录：{rid}"))?
        } else {
            &runs[0]
        };

        let log_path_opt: Option<&str> = match (kind, target_id_arg) {
            ("build", Some(tid)) => run
                .targets
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.build_log_path.as_deref()),
            ("upload", Some(tid)) => run
                .targets
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.upload_log_path.as_deref()),
            ("cd", Some(tid)) => run
                .targets
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.cd_log_path.as_deref()),
            ("summary", _) => run.run_log_path.as_deref(),
            (other, _) => return Err(format!("不支持的日志类型或缺少 target_id：{other}")),
        };

        let raw_lines: Vec<String> = if let Some(lp) = log_path_opt {
            let p = Path::new(lp);
            let canon = p
                .canonicalize()
                .map_err(|e| format!("日志文件不可访问 · {e}"))?;
            if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
                return Err("日志文件路径超出工作区 CI/CD 日志根目录，已拒绝读取".into());
            }
            crate::cicd::read_log_tail_lines(&canon, tail)
                .map_err(|e| format!("读取日志文件失败 · {e}"))?
        } else {
            let start = run.log_tail.len().saturating_sub(tail);
            run.log_tail[start..].to_vec()
        };

        let lines: Vec<String> = raw_lines
            .into_iter()
            .map(|l| scrubber.scrub(&gitspace_domain::strip_ansi_and_control(&l)))
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "found": true,
            "run_id": run.run_id,
            "env_name": run.env_name,
            "passed": run.passed,
            "cancelled": run.cancelled,
            "kind": kind,
            "target_id": target_id_arg,
            "lines": lines,
            "line_count": lines.len(),
        }))
    }
}

#[cfg(test)]
mod batch1_tests {
    use super::*;
    use crate::{LocalRegistry, identity};
    use gitspace_application::{Registration, Registry, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    use std::{fs, process::Command};
    use uuid::Uuid;

    #[test]
    fn resolve_effective_policy_respects_global_layer_denial() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data_dir = temp.path().join("data");
        let ws_dir = temp.path().join("ws");
        fs::create_dir_all(&ws_dir)?;
        let ws_canon = ws_dir.canonicalize()?;
        let st = Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&ws_canon)
            .output()?;
        assert!(st.status.success());

        let db = LocalRegistry::at(data_dir);
        let key = WorkspaceKey::fresh();
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: key,
                common: identity(&ws_canon.join(".git"))?,
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(key);
        next.workspaces.push(entry.clone());
        db.publish(
            &before,
            &next,
            Some(&Registration {
                workspace: entry.clone(),
                repositories: vec![co],
            }),
        )?;

        // 全局层禁用 `permissions` 中的 `mcp_edit` 与 `mount`（仅保留 `read`）。
        fs::write(
            db.global_policy_path(),
            r#"{"schema_version":1,"layer":{"permissions":{"set":["read"]}}}"#,
        )?;
        let handler = WorkspaceMcpHandler::new(&db, crate::mcp::WorkspaceMcpScope::ActiveOnly);
        let (_, eff) = handler
            .resolve_effective_policy(
                &entry,
                ".",
                None,
                &[gitspace_domain::policy::Operation::McpEdit],
            )
            .map_err(std::io::Error::other)?;
        assert!(
            !eff.allowed
                .contains(&gitspace_domain::policy::Operation::McpEdit)
        );
        let (_, mount_eff) = handler
            .resolve_effective_policy(
                &entry,
                ".",
                None,
                &[gitspace_domain::policy::Operation::Mount],
            )
            .map_err(std::io::Error::other)?;
        assert!(
            !mount_eff
                .allowed
                .contains(&gitspace_domain::policy::Operation::Mount)
        );
        Ok(())
    }
}
