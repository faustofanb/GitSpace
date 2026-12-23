//! 工作区级 MCP 只读 CI/CD 状态与日志查询工具。

use super::{WorkspaceMcpHandler, helpers::parse_args};
use gitspace_domain::{
    WorkspaceKey,
    cicd::{CicdWorkspaceConfigV2, ConnectionKind},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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
                        && (upper.contains("PASSWORD")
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

    pub(super) fn tool_cicd_status(&self, args: &Value) -> Result<Value, String> {
        let params: CicdStatusArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let cfg_v2 = self.db.load_cicd_config_v2(entry.key).unwrap_or_default();
        let cfg = crate::cicd::v2::project_v2_to_v1(&cfg_v2);
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        let runs_v2 = self.db.load_cicd_runs_v2(entry.key).unwrap_or_default();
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
                    "pre_build_cmd": t.pre_build_cmd,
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
        Ok(json!({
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
                    "error": j.error,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }))
    }

    pub(super) fn tool_cicd_run_logs(&self, args: &Value) -> Result<Value, String> {
        let params: CicdRunLogsArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let cfg_v2 = self.db.load_cicd_config_v2(entry.key).unwrap_or_default();
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        let runs_v2 = self.db.load_cicd_runs_v2(entry.key).unwrap_or_default();
        let (scrubber, allowed_roots) = self.collect_cicd_scrubber_and_roots(entry.key, &cfg_v2);
        if let Some(jid) = params
            .job_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let run_id_arg = params
                .run_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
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
            let tail = params.tail.unwrap_or(200).clamp(1, 1000) as usize;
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
        if runs.is_empty() {
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "found": false,
                "lines": [],
            }));
        }
        let run_id_arg = params
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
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
        let tail = params.tail.unwrap_or(200).clamp(1, 1000) as usize;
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
