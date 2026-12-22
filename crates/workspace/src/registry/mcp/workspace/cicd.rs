//! 工作区级 MCP 只读 CI/CD 状态与日志查询工具。

use super::{
    WorkspaceMcpHandler,
    helpers::{parse_args},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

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
    kind: Option<String>,
    #[serde(default)]
    tail: Option<u64>,
}

impl WorkspaceMcpHandler<'_> {
    pub(super) fn tool_cicd_status(&self, args: &Value) -> Result<Value, String> {
        let params: CicdStatusArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let cfg = self.db.load_cicd_config(entry.key).unwrap_or_default();
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        // 严格剥离任何凭据/密码字段，仅返回非敏感配置摘要。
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
                json!({
                    "id": e.id,
                    "name": e.name,
                    "production": e.production,
                    "require_0600": e.require_0600,
                    "has_local_script": e.deploy_script.as_deref().is_some_and(|s| !s.trim().is_empty()),
                    "server": server,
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
            "recent_runs": recent_runs,
        }))
    }

    pub(super) fn tool_cicd_run_logs(&self, args: &Value) -> Result<Value, String> {
        let params: CicdRunLogsArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let cfg = self.db.load_cicd_config(entry.key).unwrap_or_default();
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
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

        // 收集当前工作区全部可读取的环境凭据用于日志脱敏。
        let mut secrets = Vec::new();
        for env in &cfg.environments {
            if let Some(conf_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty()) {
                let prefix = env
                    .server
                    .as_ref()
                    .map(|s| crate::cicd::normalize_conf_prefix(&s.conf_prefix, &env.id))
                    .unwrap_or_else(|| crate::cicd::normalize_conf_prefix("", &env.id));
                if let Ok((_, creds)) =
                    crate::cicd::load_env_from_conf(Path::new(conf_path), &prefix, false)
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
        let scrubber = crate::cicd::SecretScrubber::new(secrets);

        // 严格限定日志路径必须位于工作区数据目录或显式配置的 `log_dir` 下。
        let mut allowed_roots = Vec::new();
        if let Ok(canon) = self.db.cicd_log_root(entry.key).canonicalize() {
            allowed_roots.push(canon);
        }
        if let Some(custom_dir) = cfg.log_dir.as_deref().filter(|s| !s.trim().is_empty())
            && let Ok(canon) = Path::new(custom_dir).canonicalize()
        {
            allowed_roots.push(canon);
        }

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
