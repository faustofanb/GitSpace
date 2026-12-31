//! 工作区 CI/CD 唯一配置的读取、验证与字段级计划。预览不访问远端或读取凭据。
use gitspace_domain::cicd::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};

/// 仓库里的 YAML 仅是显式导出的快照。旧版、人工改写的文件不自动覆盖。
pub fn export_snapshot(
    root: &std::path::Path,
    pipe: &PipelineSpec,
) -> io::Result<std::path::PathBuf> {
    use std::{fs, io::Write};
    let id = &pipe.id;
    if id.trim().is_empty() || id.contains(['/', '\\']) || matches!(id.as_str(), "." | "..") {
        return Err(io::Error::other("流水线 ID 不可用于文件名"));
    }
    let yaml = export_pipeline_yaml(pipe);
    if import_pipeline_yaml(&yaml).map_err(io::Error::other)? != *pipe {
        return Err(io::Error::other("YAML 快照回读不一致"));
    }
    let mut dir = root.canonicalize()?;
    for part in [".gitspace", "pipelines"] {
        dir.push(part);
        if !dir.try_exists()? {
            fs::create_dir(&dir)?;
        }
        if !dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("YAML 导出目录不可为符号链接"));
        }
    }
    let _guard = super::super::DirLockGuard::acquire(dir.join(".export.lock"))?;
    let path = dir.join(format!("{id}.yaml"));
    let body = format!("# gitspace-sha256 {}\n{yaml}", digest(yaml.as_bytes()));
    let existing = if path.try_exists()? {
        if !path.symlink_metadata()?.is_file() {
            return Err(io::Error::other("YAML 必须为普通文件"));
        }
        let old = fs::read_to_string(&path)?;
        if old == body {
            return Ok(path);
        }
        let unchanged = old.split_once('\n').is_some_and(|(hash, text)| {
            hash == format!("# gitspace-sha256 {}", digest(text.as_bytes()))
        });
        if !unchanged {
            return Err(io::Error::other(
                "已有 YAML 由外部维护或已被改写，请先比对并保留原件",
            ));
        }
        Some(old)
    } else {
        None
    };
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(body.as_bytes())?;
    tmp.as_file().sync_all()?;
    if let Some(old) = existing {
        if fs::read_to_string(&path)? != old {
            return Err(io::Error::other("写入前 YAML 已变化"));
        }
        tmp.persist(&path)
    } else {
        tmp.persist_noclobber(&path)
    }
    .map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(dir_f) = fs::File::open(&dir) {
        let _ = dir_f.sync_all();
    }
    if fs::read_to_string(&path)? != body {
        return Err(io::Error::other("YAML 写后内容不一致"));
    }
    Ok(path)
}

/// 只展示范围，避免在确认框直接回显凭据、脚本或请求体。
pub fn import_impact(previous: Option<&PipelineSpec>, incoming: &PipelineSpec) -> String {
    let old = previous.map_or(&[][..], |p| p.jobs.as_slice());
    let mut changes = vec![format!(
        "{} · {} 个节点，影响共用此流水线的所有环境",
        incoming.id,
        incoming.jobs.len()
    )];
    if let Some(prev) = previous
        && (prev.stages != incoming.stages
            || prev.inputs != incoming.inputs
            || prev.fail_fast != incoming.fail_fast)
    {
        changes.push("阶段、参数或失败策略有变化".into());
    }
    for job in &incoming.jobs {
        match old.iter().find(|j| j.id == job.id) {
            None => changes.push(format!("新增节点 {}", job.id)),
            Some(base) if base != job => {
                let mut parts = Vec::new();
                for step in &job.steps {
                    match base.steps.iter().find(|s| s.id == step.id) {
                        None => parts.push(format!("新增 {}", step.id)),
                        Some(before) if before != step => parts.push(format!("修改 {}", step.id)),
                        _ => {}
                    }
                }
                for step in &base.steps {
                    if !job.steps.iter().any(|s| s.id == step.id) {
                        parts.push(format!("删除 {}", step.id));
                    }
                }
                changes.push(format!("变更节点 {} · {}", job.id, parts.join("、")));
            }
            _ => {}
        }
    }
    for job in old {
        if !incoming.jobs.iter().any(|j| j.id == job.id) {
            changes.push(format!("删除节点 {}", job.id));
        }
    }
    changes.join("\n")
}

/// 跨三个发布应用批量更换连接，验证步骤白名单、序列化和本次执行范围。
#[test]
fn delivery_regression_wgt_batch_and_scope() -> Result<(), String> {
    let mut cfg = CicdWorkspaceConfigV2::default();
    for env in &mut cfg.environments {
        for id in ["api-a", "api-b"] {
            env.connections.push(ConnectionProfile {
                id: id.into(),
                name: id.into(),
                kind: ConnectionKind::HttpApi(HttpApiConnectionSpec {
                    base_url: format!("https://{id}.invalid"),
                    ..Default::default()
                }),
            });
        }
    }
    let mut changes = Vec::new();
    for id in ["mobile-a", "mobile-b", "mobile-c"] {
        let mut job = super::build_job_from_template(
            super::JobTemplateKind::UniAppWgtOta,
            id,
            id,
            Some(id),
            "",
            "api-a",
        );
        job.enabled = true;
        for step in &job.steps {
            if matches!(step.kind, StepKind::HttpRequest(_)) {
                changes.push(json!({"pipeline_id":"main","job_id":id,"step_id":step.id,"field":"connection_id","value":"api-b"}));
            }
        }
        cfg.pipelines[0].jobs.push(job);
    }
    let mut web = super::build_job_from_template(
        super::JobTemplateKind::CustomCommand,
        "web",
        "web",
        None,
        "",
        "",
    );
    web.enabled = true;
    web.needs.push(JobDependency {
        job_id: "mobile-a".into(),
        trigger: DependencyTrigger::OnSuccess,
    });
    let step = web
        .steps
        .iter()
        .find(|s| matches!(s.kind, StepKind::Command(_)))
        .ok_or("缺少命令")?;
    changes.push(json!({"pipeline_id":"main","job_id":"web","step_id":step.id,"field":"pre_cmd","value":["pnpm","install","--frozen-lockfile"]}));
    cfg.pipelines[0].jobs.push(web);
    let before = cfg.clone();
    assert_eq!(
        temporary_scope(&cfg.pipelines[0], "+web", None)?,
        BTreeSet::from(["mobile-a".into(), "web".into()])
    );
    assert!(temporary_scope(&cfg.pipelines[0], "missing", None).is_err());
    let diff = plan(&mut cfg, &json!(changes).to_string())?;
    assert_eq!(diff.as_array().map(Vec::len), Some(changes.len()));
    assert!(changes.len() > 3);
    for job in &mut cfg.pipelines[0].jobs {
        for step in &mut job.steps {
            match &mut step.kind {
                StepKind::HttpRequest(h) => {
                    assert_eq!(h.connection_id.as_deref(), Some("api-b"));
                    h.connection_id = Some("api-a".into());
                }
                StepKind::Command(c) if job.id == "web" => {
                    assert_eq!(c.pre_cmd, ["pnpm", "install", "--frozen-lockfile"]);
                    c.pre_cmd.clear();
                }
                _ => {}
            }
        }
    }
    assert_eq!(before, cfg);
    Ok(())
}

/// 从同一磁盘版本创建两个修改，验证显式 null、YAML 回读和过期写入拒绝。
#[test]
fn delivery_regression_settings() -> io::Result<()> {
    use crate::registry::LocalRegistry;
    let tmp = tempfile::tempdir()?;
    let key = gitspace_domain::WorkspaceKey::fresh();
    let root = tmp.path().join(key.0.to_string());
    std::fs::create_dir_all(&root)?;
    let db = LocalRegistry::at(tmp.path().to_owned());
    let mut cfg = CicdWorkspaceConfigV2::default();
    let mut job = super::build_job_from_template(
        super::JobTemplateKind::RemoteSshDeploy,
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
    cfg.pipelines[0].jobs.push(job);
    db.save_cicd_config_v2(key, &cfg)?;
    let stale = db.load_cicd_config_v2(key)?;
    let mut changed = stale.clone();
    let request = json!([{"pipeline_id":"main","job_id":"release","step_id":id,"field":"remote_dest_path","value":null}]);
    let diff = plan(&mut changed, &request.to_string()).map_err(io::Error::other)?;
    assert_eq!(diff[0]["effects"].as_array().map(Vec::len), Some(2));
    assert_eq!(changed.runner, stale.runner);
    assert_eq!(changed.environments, stale.environments);
    assert!(
        plan(
            &mut stale.clone(),
            &request.to_string().replace(",\"value\":null", "")
        )
        .is_err()
    );
    let mut arg_change = request.clone();
    arg_change[0]["field"] = json!("remote_script_args");
    arg_change[0]["value"] = json!([]);
    let mut args = changed.clone();
    plan(&mut args, &arg_change.to_string()).map_err(io::Error::other)?;
    assert!(
        matches!(&args.pipelines[0].jobs[0].steps[0].kind,StepKind::SshExec(x) if x.delivery.clear_args)
    );
    arg_change[0]["value"] = Value::Null;
    plan(&mut args, &arg_change.to_string()).map_err(io::Error::other)?;
    assert_eq!(args, changed);
    db.persist_cicd_checked(key, &changed)?;
    assert!(db.persist_cicd_checked(key, &stale).is_err());
    let disk = db.load_cicd_config_v2(key)?;
    let p = &disk.pipelines[0];
    assert_eq!(
        &import_pipeline_yaml(&export_pipeline_yaml(p)).map_err(io::Error::other)?,
        p
    );
    assert!(
        matches!(&p.jobs[0].steps[0].kind,StepKind::SshExec(x) if x.remote_dest_path.is_none())
    );
    let exported = export_snapshot(tmp.path(), &stale.pipelines[0])?;
    export_snapshot(tmp.path(), p)?;
    assert_eq!(
        import_pipeline_yaml(&std::fs::read_to_string(&exported)?).map_err(io::Error::other)?,
        *p
    );
    std::fs::write(&exported, "manual")?;
    assert!(export_snapshot(tmp.path(), p).is_err());
    assert_eq!(std::fs::read_to_string(exported)?, "manual");
    let path = root.join("cicd-config.json");
    std::fs::write(&path, b"{broken")?;
    assert!(db.load_cicd_config_v2(key).is_err());
    assert!(db.persist_cicd_checked(key, &changed).is_err());
    assert_eq!(std::fs::read(path)?, b"{broken");
    Ok(())
}

/// 使用完整磁盘字节绑定版本，避免同一路径、时间戳复用。
pub(crate) fn digest(raw: &[u8]) -> String {
    let mut h = gitspace_application::Sha256Hasher::new();
    h.update(raw);
    h.finalize_hex()
}

/// 区分语法错误、未知版本与模型错误，避免 v2 失败后被宽松 v1 模型误接收。
pub(super) fn decode(raw: &[u8]) -> io::Result<CicdWorkspaceConfigV2> {
    let v: Value = serde_json::from_slice(raw).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "CI/CD JSON 无效，第 {} 行第 {} 列，已保留原件",
                e.line(),
                e.column()
            ),
        )
    })?;
    match v.get("schema_version").map(Value::as_u64) {
        Some(Some(2)) if v.get("pipelines").is_some() => serde_json::from_value(v)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CI/CD v2 模型解析失败")),
        Some(Some(1)) | None if v.get("targets").is_some() => serde_json::from_value(v)
            .map(|old| super::migrate_v1_to_v2(&old))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CI/CD v1 配置迁移失败")),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CI/CD 配置版本不支持或缺少流水线字段",
        )),
    }
}

/// 按稳定 ID 合并模型之外的历史扩展，用户主动删除的模型字段不还原。
pub(super) fn retain_unknown(raw: &Value, known: &Value, new: &mut Value) {
    match (raw, known, new) {
        (Value::Object(r), Value::Object(k), Value::Object(n)) => {
            for (key, item) in r {
                if !k.contains_key(key) {
                    n.entry(key.clone()).or_insert_with(|| item.clone());
                } else if let Some(to) = n.get_mut(key) {
                    retain_unknown(item, &k[key], to);
                }
            }
        }
        (Value::Array(r), Value::Array(k), Value::Array(n)) => {
            for (i, item) in n.iter_mut().enumerate() {
                let idx = match item.get("id") {
                    Some(id) => r.iter().position(|o| o.get("id") == Some(id)),
                    None => Some(i),
                };
                if let Some(idx) = idx
                    && let (Some(old), Some(base)) = (r.get(idx), k.get(idx))
                {
                    retain_unknown(old, base, item);
                }
            }
        }
        _ => {}
    }
}

/// JSON 模板结构、轮询与字段名共用校验，表达式值仅在运行时求值。
pub fn validate_http(h: &HttpRequestStep) -> io::Result<()> {
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    if !token(&h.method)
        || h.expected_statuses.iter().any(|n| !(100..600).contains(n))
        || h.headers.keys().any(|k| !token(k))
    {
        return Err(io::Error::other("HTTP 方法、请求头名称或预期状态码不合法"));
    }
    if let Some(w) = &h.wait_until_ready
        && (w.max_wait_secs == 0
            || w.interval_secs == 0
            || w.retry_statuses
                .iter()
                .any(|n| *n != 0 && !(100..600).contains(n)))
    {
        return Err(io::Error::other("就绪轮询要求正等待时间及有效状态码"));
    }
    if let Some(body) = h.body_json.as_deref().filter(|v| !v.trim().is_empty()) {
        if !h.multipart_fields.is_empty() || !h.multipart_files.is_empty() {
            return Err(io::Error::other("不可同时发送 JSON 和 multipart"));
        }
        super::steps::http::render_body(body, |expr| {
            if expr[3..expr.len() - 2].trim().is_empty() {
                Err(io::Error::other("JSON 表达式为空"))
            } else {
                Ok("null".into())
            }
        })?;
    }
    let field = |v: &str| !v.trim().is_empty() && !v.contains(['=', '\r', '\n', '\0', '"', ';']);
    if h.multipart_fields.iter().any(|f| !field(&f.name))
        || h.multipart_files.iter().any(|f| {
            !field(&f.name)
                || f.path.trim().is_empty()
                || f.content_type
                    .as_deref()
                    .is_some_and(|t| !t.split_once('/').is_some_and(|(a, b)| token(a) && token(b)))
        })
    {
        return Err(io::Error::other("Multipart 名称、路径或 MIME 类型不合法"));
    }
    // 缺省值可流入后续请求，只允许非敏感常量。不得跳过认证、业务断言或写入回执。
    for x in h
        .extract_outputs
        .iter()
        .filter(|x| !x.fallback_by_env.is_empty())
    {
        let safe = |v: &str| {
            !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if x.secret
            || !h.method.eq_ignore_ascii_case("GET")
            || !h
                .json_assertions
                .iter()
                .any(|a| matches!(a.op, JsonAssertOp::Equals(_) | JsonAssertOp::In(_)))
            || x.fallback_by_env
                .iter()
                .any(|(env, v)| !safe(env) || !safe(v))
        {
            return Err(io::Error::other(
                "提取缺省值仅允许带业务值断言的 GET 非敏感输出，环境和常量限字母、数字、点、横线及下划线",
            ));
        }
    }
    let mut outputs = BTreeSet::new();
    if h.extract_outputs.iter().any(|x| {
        x.output_key.trim().is_empty()
            || !outputs.insert(&x.output_key)
            || x.json_path.trim().is_empty()
    }) || h
        .json_assertions
        .iter()
        .any(|a| a.path.trim().is_empty() || matches!(&a.op,JsonAssertOp::In(v) if v.is_empty()))
    {
        return Err(io::Error::other("输出重复或缺少 JSON 路径、断言值"));
    }
    Ok(())
}

/// 配置与 YAML 统一使用领域 DAG 检查和敏感字段规则。
pub fn validate(cfg: &CicdWorkspaceConfigV2) -> io::Result<()> {
    if cfg.schema_version != 2 {
        return Err(io::Error::other("仅支持保存 v2"));
    }
    for env in &cfg.environments {
        for conn in &env.connections {
            if let ConnectionKind::SshHost(spec) = &conn.kind {
                let v1 = super::migrate::ssh_v2_to_v1(spec);
                if !v1.host.trim().is_empty() {
                    super::super::conf::validate_server_ssh_config(&v1)?;
                } else {
                    for cmd_val in [
                        v1.preflight_cmd.as_deref(),
                        v1.remote_ops.status_cmd.as_deref(),
                        v1.remote_ops.list_backups_cmd.as_deref(),
                        v1.remote_ops.rollback_cmd.as_deref(),
                        v1.remote_ops.service_logs_cmd.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if cmd_val.contains(['\0', '\n', '\r']) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!(
                                    "环境 {} 连接 {} 远端命令包含非法换行或空字符",
                                    env.id, conn.id
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }
    let mut ids = BTreeSet::new();
    for p in &cfg.pipelines {
        if !ids.insert(&p.id)
            || p.id.is_empty()
            || p.id.contains(['/', '\\'])
            || matches!(p.id.as_str(), "." | "..")
        {
            return Err(io::Error::other("流水线 ID 重复或路径非法"));
        }
        if !p.jobs.is_empty() {
            validate_pipeline_dag(&p.stages, &p.jobs).map_err(|e| io::Error::other(e.message))?;
            dag::validate_step_references(p).map_err(io::Error::other)?;
        }
        for j in &p.jobs {
            let mut seen = BTreeSet::new();
            for s in &j.steps {
                if s.id.trim().is_empty() || !seen.insert(&s.id) {
                    return Err(io::Error::other(format!("{} 步骤 ID 为空或重复", j.id)));
                }
                if let StepKind::SshExec(x) = &s.kind {
                    if x.remote_dest_path
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                        && x.remote_staged_path.trim().is_empty()
                    {
                        return Err(io::Error::other(format!(
                            "{}.{} 落盘前须配置暂存制品",
                            j.id, s.id
                        )));
                    }
                    for field in [&x.remote_staged_path, &x.target_key] {
                        if field.contains(['\0', '\n', '\r']) || field.contains("secrets.") {
                            return Err(io::Error::other(
                                "禁止在暂存或目标标识中嵌入敏感值或控制字符",
                            ));
                        }
                    }
                    if x.remote_dest_path
                        .as_ref()
                        .is_some_and(|d| d.contains("secrets."))
                    {
                        return Err(io::Error::other("禁止以凭据拼接落盘路径"));
                    }
                    if let Some(d) = x
                        .remote_dest_path
                        .as_deref()
                        .filter(|d| !d.trim().is_empty() && !d.contains("${{"))
                    {
                        super::super::cd::resolve_remote_dest_path(
                            d, "env", "target", "/app", "artifact",
                        )?;
                    }
                    if x.delivery.disable_script
                        && x.remote_dest_path
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty())
                    {
                        return Err(io::Error::other("仅落盘模式必须提供目标路径"));
                    }
                    if x.delivery.clear_args && !x.remote_script_args.is_empty() {
                        return Err(io::Error::other("显式空参数与步骤参数冲突"));
                    }
                }
                if let StepKind::HttpRequest(h) = &s.kind {
                    for env in h
                        .extract_outputs
                        .iter()
                        .flat_map(|x| x.fallback_by_env.keys())
                    {
                        if !cfg.environments.iter().any(|e| &e.id == env) {
                            return Err(io::Error::other(format!(
                                "{}.{} 缺省值引用了不存在的环境 {env}",
                                j.id, s.id
                            )));
                        }
                    }
                    validate_http(h)
                        .map_err(|e| io::Error::other(format!("{}.{} · {e}", j.id, s.id)))?;
                }
            }
        }
        if !p.jobs.is_empty()
            && import_pipeline_yaml(&export_pipeline_yaml(p)).map_err(io::Error::other)? != *p
        {
            return Err(io::Error::other("YAML 回读与流水线不一致"));
        }
    }
    Ok(())
}

/// 仅允许有限字段，不接受 JSON Pointer、任意程序或服务控制命令。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldChange {
    pipeline_id: String,
    job_id: String,
    step_id: String,
    field: String,
    #[serde(deserialize_with = "required_value")]
    value: Value,
}

/// 缺字段为错误，显式 null 仍为合法 JSON 值。
fn required_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
    Value::deserialize(d)
}

/// 在内存副本应用一批精确操作，所有目标与字段均通过后才允许上层保存。
pub(crate) fn plan(cfg: &mut CicdWorkspaceConfigV2, raw: &str) -> Result<Value, String> {
    let changes: Vec<FieldChange> = serde_json::from_str(raw)
        .map_err(|_| "changes_json 必须是包含明确 value 的字段变更数组")?;
    if changes.is_empty() || changes.len() > 64 {
        return Err("每次应提交 1–64 项变更".into());
    }
    let mut touched = BTreeSet::new();
    let mut diffs = Vec::new();
    for c in changes {
        if !touched.insert((
            c.pipeline_id.clone(),
            c.job_id.clone(),
            c.step_id.clone(),
            c.field.clone(),
        )) {
            return Err("拒绝重复变更同一字段".into());
        }
        if c.field == "composition" {
            let (draft, summary) =
                composition::preview(cfg, &c.pipeline_id, &c.job_id, &c.value.to_string())?;
            let manual = !matches!(c.value["action"].as_str(), Some("capture" | "detach"));
            diffs.push(
                json!({"pipeline_id":c.pipeline_id,"job_id":c.job_id,"field":c.field,
                "effect":summary,"desktop_confirmation":manual}),
            );
            *cfg = draft;
            continue;
        }
        let step = cfg
            .pipelines
            .iter_mut()
            .find(|p| p.id == c.pipeline_id)
            .and_then(|p| p.jobs.iter_mut().find(|j| j.id == c.job_id))
            .and_then(|j| j.steps.iter_mut().find(|s| s.id == c.step_id))
            .ok_or("流水线、节点或步骤不存在")?;
        let field = c.field.as_str();
        // 每次只允许一个已存在输出在单个环境中的缺省值变更，不可修改提取路径或解密标志。
        if field == "http_fallback" {
            let StepKind::HttpRequest(h) = &mut step.kind else {
                return Err("仅 HTTP 请求可配置缺省值".into());
            };
            let env = c.value["environment"].as_str().ok_or("缺少环境")?;
            let key = c.value["output_key"].as_str().ok_or("缺少输出键")?;
            let profile = cfg
                .environments
                .iter()
                .find(|e| e.id == env)
                .ok_or("环境不存在")?;
            let output = h
                .extract_outputs
                .iter_mut()
                .find(|x| x.output_key == key && !x.secret)
                .ok_or("未找到指定的非敏感输出")?;
            let before = output.fallback_by_env.get(env).cloned();
            match c.value.get("default") {
                Some(Value::Null) => {
                    output.fallback_by_env.remove(env);
                }
                Some(Value::String(v)) => {
                    output.fallback_by_env.insert(env.into(), v.clone());
                }
                _ => return Err("default 必须是字符串或 null".into()),
            }
            let after = output.fallback_by_env.get(env);
            if before.as_ref() == after {
                return Err("目标缺省值未变化".into());
            }
            diffs.push(json!({"pipeline_id":c.pipeline_id,"job_id":c.job_id,"step_id":c.step_id,
                "field":field,"environment":env,"production":profile.production,
                "require_approval":profile.require_approval,"output_key":key,
                "before":before,"after":after,"precedence":"响应非空值优先，仅业务断言通过后允许回退"}));
            continue;
        }
        let allowed = match &step.kind {
            StepKind::SshExec(_) => matches!(
                field,
                "remote_dest_path" | "remote_script_args" | "connection_id"
            ),
            StepKind::HttpRequest(_) | StepKind::SshUpload(_) => field == "connection_id",
            StepKind::Command(cmd) => {
                field == "pre_cmd"
                    && cmd.pre_cmd.is_empty()
                    && serde_json::from_value::<Vec<String>>(c.value.clone()).is_ok_and(|argv| {
                        super::super::process::is_install(&argv)
                            && argv.first().is_some_and(|p| !p.contains(['/', '\\', '.']))
                            && argv.iter().skip(2).all(|f| {
                                matches!(
                                    f.as_str(),
                                    "--frozen-lockfile"
                                        | "--immutable"
                                        | "--prefer-offline"
                                        | "--ignore-scripts"
                                )
                            })
                    })
            }
            _ => false,
        };
        if !allowed {
            return Err("字段受保护或类型不支持".into());
        }
        let mut kind = serde_json::to_value(&step.kind).map_err(|_| "读取步骤失败")?;
        let old = kind[field].clone();
        let args_mode = field == "remote_script_args";
        let clear_args = args_mode && c.value.as_array().is_some_and(Vec::is_empty);
        let restore = args_mode && c.value.is_null();
        let was_clear = matches!(&step.kind,StepKind::SshExec(x) if x.delivery.clear_args);
        if old == c.value && (!args_mode || was_clear == clear_args)
            || restore && old == json!([]) && !was_clear
        {
            return Err("目标字段已经是请求值".into());
        }
        if field == "connection_id" {
            let id = c
                .value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("须显式指定连接")?;
            if cfg.environments.is_empty()
                || cfg.environments.iter().any(|env| {
                    !env.find_connection(id).is_some_and(|conn| {
                        matches!(
                            (&step.kind, &conn.kind),
                            (
                                StepKind::HttpRequest(_),
                                ConnectionKind::HttpApi(_) | ConnectionKind::Webhook(_)
                            ) | (
                                StepKind::SshExec(_) | StepKind::SshUpload(_),
                                ConnectionKind::SshHost(_)
                            )
                        )
                    })
                })
            {
                return Err("连接不存在、类型不符或部分环境缺少同名连接".into());
            }
        }
        kind[field] = if restore { json!([]) } else { c.value.clone() };
        let mut next: StepKind = serde_json::from_value(kind).map_err(|_| "字段类型不匹配")?;
        if args_mode && let StepKind::SshExec(x) = &mut next {
            parse_args(&format_args(&x.remote_script_args))?;
            x.delivery.clear_args = clear_args;
        }
        let effects: Vec<_> = cfg
            .environments
            .iter()
            .map(|env| {
                json!({
                    "environment":env.id,"production":env.production,
                    "before":step_preview(&step.kind,env),"after":step_preview(&next,env)
                })
            })
            .collect();
        let hide = field == "remote_script_args";
        diffs.push(json!({"pipeline_id":c.pipeline_id,"job_id":c.job_id,"step_id":c.step_id,"field":field,
            "before":if hide{json!({"count":old.as_array().map(Vec::len),"explicit_empty":was_clear})}else{old},
            "after":if hide{json!({"count":c.value.as_array().map(Vec::len),"explicit_empty":clear_args,"inherit":restore})}else{c.value},"effects":effects}));
        step.kind = next;
    }
    validate(cfg).map_err(|e| e.to_string())?;
    Ok(json!(diffs))
}

/// 只显示占位符与来源，绝不回显疑似敏感的常量参数。
pub fn step_preview(kind: &StepKind, env: &EnvironmentProfile) -> String {
    if let StepKind::HttpRequest(h) = kind {
        let link = h.connection_id.as_deref().unwrap_or("绝对 URL");
        let wait = if h.wait_until_ready.is_none() {
            "不轮询"
        } else if matches!(
            h.method.to_ascii_uppercase().as_str(),
            "GET" | "HEAD" | "OPTIONS"
        ) {
            "就绪轮询"
        } else {
            "写请求不自动轮询"
        };
        return format!(
            "{} · HTTP {} · {link} · {wait} · 断言 {} · 输出 {} · 文件 {} · 本环境缺省输出 [{}]",
            env.name,
            h.method,
            h.json_assertions.len(),
            h.extract_outputs.len(),
            h.multipart_files.len(),
            h.extract_outputs
                .iter()
                .filter(|x| x.fallback_by_env.contains_key(&env.id))
                .map(|x| x.output_key.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let StepKind::Command(c) = kind {
        let preparation = if c.pre_cmd.is_empty() {
            "执行前按工作目录检查依赖"
        } else if super::super::process::is_install(&c.pre_cmd) {
            "显式安装，避免自动重复安装，仍检查关联构建"
        } else {
            "自定义准备命令"
        };
        return format!(
            "{} · {} · 主命令 {} 个参数",
            env.name,
            preparation,
            c.argv.len()
        );
    }
    let StepKind::SshExec(x) = kind else {
        return kind.label().into();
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
        return "缺少 SSH 连接".into();
    };
    let dest = x
        .remote_dest_path
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let script = if x.delivery.disable_script {
        ""
    } else {
        x.remote_script_override
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&host.remote_script)
    };
    let (src, args) = if x.delivery.clear_args {
        ("空参数", &[][..])
    } else if x.remote_script_args.is_empty() {
        ("继承连接", &host.remote_script_args[..])
    } else {
        ("步骤", &x.remote_script_args[..])
    };
    let effective = dest.unwrap_or(&x.remote_staged_path);
    let args = args
        .iter()
        .map(|s| match s.as_str() {
            "{artifact}" | "{remote_artifact}" => effective,
            "{remote_staged}" => &x.remote_staged_path,
            "{remote_app_dir}" => &host.remote_app_dir,
            "{target}" => &x.target_key,
            "{artifact_name}" | "{branch}" | "{commit}" | "{env}" | "{dry_run_flag}" => s,
            _ => "***",
        })
        .map(super::super::cd::shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{} · {} · {} · 上传清理 {} · 目标操作 {} · 额外复制 {} 次 · {} {} {} · {}",
        env.name,
        id,
        delivery_mode(
            !x.remote_staged_path.is_empty(),
            dest.is_some(),
            !script.is_empty()
        ),
        if host.keep_uploaded_artifact {
            "保留"
        } else {
            "SSH 用户"
        },
        if host.use_sudo { "sudo" } else { "SSH 用户" },
        u8::from(dest.is_some()),
        src,
        script,
        args,
        if x.delivery.require_cleanup {
            "强制清理"
        } else {
            "清理失败告警"
        }
    )
}
