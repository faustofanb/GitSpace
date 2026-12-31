//! v1 → v2 CI/CD 配置与运行记录的无损双向迁移、一次性备份与 `LocalRegistry` 持久化扩展。

use super::super::{
    CicdRunMode, CicdRunRecord, CicdTargetConfig, CicdToolchainConfig, CicdWorkspaceConfig,
    DeployEnv, DirtyBranchPolicy, RemoteOpsTemplates, ServerSshConfig, SshAuthMode,
    TargetRunRecord, TargetStage,
    pipeline::{self, DeployStage},
};
use super::templates::build_wgt_split_steps;
use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use gitspace_domain::{WorkspaceKey, cicd::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::PathBuf,
};

/// 将 v1 `ServerSshConfig` 转换为 v2 `SshConnectionSpec`。
pub fn ssh_v1_to_v2(s: &ServerSshConfig) -> SshConnectionSpec {
    SshConnectionSpec {
        host: s.host.clone(),
        port: s.port,
        user: s.user.clone(),
        auth_mode: match s.auth_mode {
            SshAuthMode::Key => SshAuthModeV2::Key,
            SshAuthMode::Password => SshAuthModeV2::Password,
        },
        ssh_key_path: s.ssh_key_path.clone(),
        use_sudo: s.use_sudo,
        conf_prefix: s.conf_prefix.clone(),
        remote_app_dir: s.remote_app_dir.clone(),
        remote_upload_dir: s.remote_upload_dir.clone(),
        keep_uploaded_artifact: s.keep_uploaded_artifact,
        remote_script: s.remote_script.clone(),
        remote_script_args: s.remote_script_args.clone(),
        preflight_cmd: s.preflight_cmd.clone(),
        health_check_url: s.health_check_url.clone(),
        health_timeout_secs: s.health_timeout_secs,
        remote_ops: RemoteOpsTemplatesV2 {
            status_cmd: s.remote_ops.status_cmd.clone(),
            list_backups_cmd: s.remote_ops.list_backups_cmd.clone(),
            rollback_cmd: s.remote_ops.rollback_cmd.clone(),
            service_logs_cmd: s.remote_ops.service_logs_cmd.clone(),
        },
    }
}

/// 将 v2 `SshConnectionSpec` 投影回 v1 `ServerSshConfig`（复用既有 SSH/SCP/运维引擎）。
pub fn ssh_v2_to_v1(s: &SshConnectionSpec) -> ServerSshConfig {
    ServerSshConfig {
        host: s.host.clone(),
        port: s.port,
        user: s.user.clone(),
        auth_mode: match s.auth_mode {
            SshAuthModeV2::Key => SshAuthMode::Key,
            SshAuthModeV2::Password => SshAuthMode::Password,
        },
        ssh_key_path: s.ssh_key_path.clone(),
        use_sudo: s.use_sudo,
        conf_prefix: s.conf_prefix.clone(),
        remote_app_dir: s.remote_app_dir.clone(),
        remote_upload_dir: s.remote_upload_dir.clone(),
        keep_uploaded_artifact: s.keep_uploaded_artifact,
        remote_script: s.remote_script.clone(),
        remote_script_args: s.remote_script_args.clone(),
        preflight_cmd: s.preflight_cmd.clone(),
        health_check_url: s.health_check_url.clone(),
        health_timeout_secs: s.health_timeout_secs,
        remote_ops: RemoteOpsTemplates {
            status_cmd: s.remote_ops.status_cmd.clone(),
            list_backups_cmd: s.remote_ops.list_backups_cmd.clone(),
            rollback_cmd: s.remote_ops.rollback_cmd.clone(),
            service_logs_cmd: s.remote_ops.service_logs_cmd.clone(),
        },
    }
}

/// 脏策略 v1 → v2。
pub fn dirty_v1_to_v2(d: DirtyBranchPolicy) -> DirtyPolicyV2 {
    match d {
        DirtyBranchPolicy::Fail => DirtyPolicyV2::Fail,
        DirtyBranchPolicy::DiscardAndContinue => DirtyPolicyV2::DiscardAndContinue,
        DirtyBranchPolicy::KeepAndBuild => DirtyPolicyV2::KeepAndBuild,
    }
}

/// 脏策略 v2 → v1。
pub fn dirty_v2_to_v1(d: DirtyPolicyV2) -> DirtyBranchPolicy {
    match d {
        DirtyPolicyV2::Fail => DirtyBranchPolicy::Fail,
        DirtyPolicyV2::DiscardAndContinue => DirtyBranchPolicy::DiscardAndContinue,
        DirtyPolicyV2::KeepAndBuild => DirtyBranchPolicy::KeepAndBuild,
    }
}

/// 工具链配置 v1 → v2。
fn toolchain_v1_to_v2(t: &CicdToolchainConfig) -> ToolchainConfigV2 {
    ToolchainConfigV2 {
        inherit_login_shell: t.inherit_login_shell_env,
        mise_bin_override: t.mise_bin_override.clone(),
        use_mise_exec: t.use_mise,
        extra_paths: t.extra_path_dirs.clone(),
        env_overrides: t.env_overrides.clone(),
    }
}

/// 工具链配置 v2 → v1。
pub fn toolchain_v2_to_v1(t: &ToolchainConfigV2) -> CicdToolchainConfig {
    CicdToolchainConfig {
        inherit_login_shell_env: t.inherit_login_shell,
        mise_bin_override: t.mise_bin_override.clone(),
        use_mise: t.use_mise_exec,
        extra_path_dirs: t.extra_paths.clone(),
        env_overrides: t.env_overrides.clone(),
    }
}

/// 将 v1 工作区配置无损迁移至 v2 DAG 声明式模型。
/// 旧目标中的 `extra_label`（如移动端 WGT 更新包）不再静默忽略，而是转换为独立的 9 步 WGT DAG 节点。
pub fn migrate_v1_to_v2(v1: &CicdWorkspaceConfig) -> CicdWorkspaceConfigV2 {
    let mut environments = Vec::with_capacity(v1.environments.len());
    let mut default_ssh_conn_id = String::new();
    let mut default_script_conn_id = String::new();

    for env in &v1.environments {
        let mut connections = Vec::new();
        if let Some(ref srv) = env.server {
            if default_ssh_conn_id.is_empty() {
                default_ssh_conn_id = "ssh-default".into();
            }
            connections.push(ConnectionProfile {
                id: "ssh-default".into(),
                name: "默认 SSH 主机".into(),
                kind: ConnectionKind::SshHost(Box::new(ssh_v1_to_v2(srv))),
            });
        }
        if let Some(ref script) = env.deploy_script
            && !script.trim().is_empty()
        {
            if default_script_conn_id.is_empty() {
                default_script_conn_id = "script-default".into();
            }
            connections.push(ConnectionProfile {
                id: "script-default".into(),
                name: "本地发布脚本".into(),
                kind: ConnectionKind::LocalScript(LocalScriptConnectionSpec {
                    script_path: script.clone(),
                    default_args: env.deploy_args.clone(),
                }),
            });
        }
        environments.push(EnvironmentProfile {
            secret_bindings: BTreeMap::new(),
            id: env.id.clone(),
            name: env.name.clone(),
            production: env.production,
            require_approval: false,
            credentials_file: env.config_path.clone(),
            require_0600: env.require_0600,
            vars: BTreeMap::new(),
            connections,
        });
    }
    if environments.is_empty() {
        environments = default_environments_v2();
    }

    let ssh_conn_ref = if default_ssh_conn_id.is_empty() {
        "ssh-default".to_owned()
    } else {
        default_ssh_conn_id.clone()
    };

    let valid_ids: BTreeSet<&str> = v1.targets.iter().map(|t| t.id.as_str()).collect();
    let uses_ssh_global =
        !default_ssh_conn_id.is_empty() || v1.environments.iter().any(|e| e.server.is_some());
    let mut target_build_id: BTreeMap<String, String> = BTreeMap::new();
    let mut target_deploy_id: BTreeMap<String, String> = BTreeMap::new();
    for t in &v1.targets {
        let is_ssh_split = t.deploy_cmd_override.is_empty() && uses_ssh_global;
        if is_ssh_split {
            target_build_id.insert(t.id.clone(), format!("{}-build", t.id));
            target_deploy_id.insert(t.id.clone(), format!("{}-deploy", t.id));
        } else {
            target_build_id.insert(t.id.clone(), t.id.clone());
            target_deploy_id.insert(t.id.clone(), t.id.clone());
        }
    }
    let mut stages = default_matrix_stages();
    if !v1.enforce_backend_before_frontend
        && let Some(other_stage) = stages.iter_mut().find(|s| s.id == "deploy-other")
    {
        other_stage.barrier = false;
    }

    let mut jobs = Vec::new();
    for t in &v1.targets {
        let eff_stage = pipeline::effective_deploy_stage(t);
        let is_ssh_split = t.deploy_cmd_override.is_empty() && uses_ssh_global;
        let repo_binding = Some(RepoBinding {
            repo_rel: t.repo_rel.clone(),
            dev_branch: t.dev_branch.clone(),
            remote_name: t.remote_name.clone(),
            reusable_deploy_dir: t.reusable_deploy_dir.clone(),
            pull_before_build: t.pull_before_primary_build,
            dirty_policy: t.dirty_branch_policy.map(dirty_v1_to_v2),
        });
        let primary_exports = if t.artifact_path.trim().is_empty() {
            Vec::new()
        } else {
            vec![ArtifactExportSpec {
                name: "primary".into(),
                path: t.artifact_path.clone(),
            }]
        };

        let mut build_steps = Vec::new();
        build_steps.push(StepSpec {
            id: "checkout".into(),
            name: "Git 检出".into(),
            enabled: true,
            phase: StepPhase::Preflight,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::GitCheckout(GitCheckoutStep {
                pull_before_build: t.pull_before_primary_build,
                dirty_policy: t.dirty_branch_policy.map(dirty_v1_to_v2),
            }),
        });
        if !t.build_cmd.is_empty() {
            build_steps.push(StepSpec {
                id: "build".into(),
                name: "构建".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::Command(CommandStep {
                    argv: t.build_cmd.clone(),
                    cwd_rel: None,
                    env: BTreeMap::new(),
                    pre_cmd: t.pre_build_cmd.clone(),
                    use_cache: t.use_build_cache || v1.cache_enabled,
                    cache_artifact_path: (!t.artifact_path.trim().is_empty())
                        .then(|| t.artifact_path.clone()),
                    workers_override: t.workers_override,
                    node_heap_override_mb: t.node_heap_override_mb,
                    background_io_override: t.background_io_override,
                }),
            });
        }
        let mut verify_art_expr = t.artifact_path.clone();
        if t.package_as_zip && !t.artifact_path.trim().is_empty() {
            build_steps.push(StepSpec {
                id: "pack".into(),
                name: "打包 ZIP".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::ArchivePack(ArchivePackStep {
                    source_path: t.artifact_path.clone(),
                    output_path: "${{ env.vars.ARTIFACT_OUT_DIR }}/dist.zip".into(),
                    format: ArchiveFormat::Zip,
                    normalize_permissions: true,
                    forbid_symlinks: t.forbid_symlinks,
                    exclude_patterns: vec![".DS_Store".into(), "*/.DS_Store".into()],
                    json_transforms: Vec::new(),
                    artifact_name: "primary".into(),
                }),
            });
            verify_art_expr = "${{ steps.pack.artifacts.primary.path }}".into();
        }
        if !verify_art_expr.trim().is_empty() {
            build_steps.push(StepSpec {
                id: "verify".into(),
                name: "制品校验".into(),
                enabled: true,
                phase: StepPhase::Verify,
                condition: None,
                continue_on_error: false,
                timeout_secs: None,
                kind: StepKind::ArtifactVerify(ArtifactVerifyStep {
                    artifact_path: verify_art_expr,
                    check_archive: t.verify_archive,
                    forbid_symlinks: t.forbid_symlinks,
                    required_entry: t.verify_required_entry.clone(),
                    entry_pattern: t.verify_entry_pattern.clone(),
                    archive_json_entry: None,
                    json_assertions: Vec::new(),
                    compute_md5: false,
                    artifact_name: Some("primary".into()),
                }),
            });
        }

        if is_ssh_split {
            // 默认生成方案 C 4 列矩阵 3 段式节点：构建(流式) → 上传(流式) → 后端部署(栅栏) → 其他端部署(栅栏)。
            let build_id = format!("{}-build", t.id);
            let upload_id = format!("{}-upload", t.id);
            let deploy_id = format!("{}-deploy", t.id);
            let mut build_dep_ids = BTreeSet::new();
            for d in &t.build_depends_on {
                if valid_ids.contains(d.as_str())
                    && d != &t.id
                    && let Some(mapped) = target_build_id.get(d)
                {
                    build_dep_ids.insert(mapped.clone());
                }
            }
            let build_needs: Vec<JobDependency> = build_dep_ids
                .into_iter()
                .map(|job_id| JobDependency {
                    job_id,
                    trigger: DependencyTrigger::OnSuccess,
                })
                .collect();
            jobs.push(JobSpec {
                id: build_id.clone(),
                name: format!("{} · 构建", t.label),
                enabled: t.enabled,
                stage_id: Some("build".into()),
                lane_id: Some("build".into()),
                group_key: Some(t.id.clone()),
                ui_pos: None,
                needs: build_needs,
                repo_binding,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: build_steps,
                artifacts: primary_exports,
            });

            jobs.push(JobSpec {
                id: upload_id.clone(),
                name: format!("{} · 上传", t.label),
                enabled: t.enabled,
                stage_id: Some("upload".into()),
                lane_id: Some("upload".into()),
                group_key: Some(t.id.clone()),
                ui_pos: None,
                needs: vec![JobDependency {
                    job_id: build_id.clone(),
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
                        connection_id: ssh_conn_ref.clone(),
                        local_path: format!("${{{{ jobs.{build_id}.artifacts.primary.path }}}}"),
                        remote_staging_name: None,
                    }),
                }],
                artifacts: Vec::new(),
            });

            let mut deploy_dep_ids = BTreeSet::new();
            deploy_dep_ids.insert(upload_id.clone());
            for d in &t.deploy_depends_on {
                if valid_ids.contains(d.as_str())
                    && d != &t.id
                    && let Some(mapped) = target_deploy_id.get(d)
                {
                    deploy_dep_ids.insert(mapped.clone());
                }
            }
            let deploy_needs: Vec<JobDependency> = deploy_dep_ids
                .into_iter()
                .map(|job_id| JobDependency {
                    job_id,
                    trigger: DependencyTrigger::OnSuccess,
                })
                .collect();
            let (deploy_stage, deploy_lane) = match eff_stage {
                DeployStage::Infra => (Some("deploy-backend".into()), Some("deploy-infra".into())),
                DeployStage::Backend => {
                    (Some("deploy-backend".into()), Some("deploy-backend".into()))
                }
                DeployStage::Frontend => {
                    (Some("deploy-other".into()), Some("deploy-frontend".into()))
                }
                DeployStage::Post => (Some("deploy-other".into()), Some("post".into())),
                DeployStage::Auto => (Some("deploy-other".into()), Some("deploy-frontend".into())),
            };
            let fallback_local_path = (!t.artifact_path.trim().is_empty())
                .then(|| format!("${{{{ jobs.{build_id}.artifacts.primary.path }}}}"));
            jobs.push(JobSpec {
                id: deploy_id,
                name: format!("{} · 远端部署", t.label),
                enabled: t.enabled,
                stage_id: deploy_stage,
                lane_id: deploy_lane,
                group_key: Some(t.id.clone()),
                ui_pos: None,
                needs: deploy_needs,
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
                        connection_id: ssh_conn_ref.clone(),
                        target_key: t.deploy_target_key.clone(),
                        remote_staged_path: format!(
                            "${{{{ jobs.{upload_id}.outputs.remote_staged }}}}"
                        ),
                        remote_dest_path: t.remote_dest_path.clone(),
                        remote_script_override: t.remote_script_override.clone(),
                        remote_script_args: t.remote_script_args_override.clone(),
                        fallback_local_path,
                        post_deploy_health_url: t.post_deploy_health_url.clone(),
                    }),
                }],
                artifacts: Vec::new(),
            });
        } else {
            let lane_id = match eff_stage {
                DeployStage::Infra => Some("deploy-infra".into()),
                DeployStage::Backend => Some("deploy-backend".into()),
                DeployStage::Frontend => Some("deploy-frontend".into()),
                DeployStage::Post => Some("post".into()),
                DeployStage::Auto => None,
            };
            let mut dep_ids = BTreeSet::new();
            for d in &t.deploy_depends_on {
                if valid_ids.contains(d.as_str())
                    && d != &t.id
                    && let Some(mapped) = target_deploy_id.get(d)
                {
                    dep_ids.insert(mapped.clone());
                }
            }
            for d in &t.build_depends_on {
                if valid_ids.contains(d.as_str())
                    && d != &t.id
                    && let Some(mapped) = target_build_id.get(d)
                {
                    dep_ids.insert(mapped.clone());
                }
            }
            let needs: Vec<JobDependency> = dep_ids
                .into_iter()
                .map(|job_id| JobDependency {
                    job_id,
                    trigger: DependencyTrigger::OnSuccess,
                })
                .collect();
            let has_local_deploy =
                !t.deploy_cmd_override.is_empty() || !default_script_conn_id.is_empty();
            if !t.deploy_cmd_override.is_empty() {
                let (prog, args) = t
                    .deploy_cmd_override
                    .split_first()
                    .map(|(p, a)| (Some(p.clone()), a.to_vec()))
                    .unwrap_or((None, Vec::new()));
                build_steps.push(StepSpec {
                    id: "deploy".into(),
                    name: "自定义发布命令".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::LocalScript(LocalScriptStep {
                        connection_id: None,
                        script_path: prog,
                        args,
                        mise_task: None,
                    }),
                });
            } else if !default_script_conn_id.is_empty() {
                build_steps.push(StepSpec {
                    id: "deploy".into(),
                    name: "执行发布脚本".into(),
                    enabled: true,
                    phase: StepPhase::Deploy,
                    condition: None,
                    continue_on_error: false,
                    timeout_secs: None,
                    kind: StepKind::LocalScript(LocalScriptStep {
                        connection_id: Some(default_script_conn_id.clone()),
                        script_path: None,
                        args: Vec::new(),
                        mise_task: None,
                    }),
                });
            }
            let stage_id = if has_local_deploy
                && matches!(eff_stage, DeployStage::Backend | DeployStage::Infra)
            {
                Some("deploy-backend".into())
            } else if has_local_deploy {
                Some("deploy-other".into())
            } else {
                Some("build".into())
            };
            jobs.push(JobSpec {
                id: t.id.clone(),
                name: t.label.clone(),
                enabled: t.enabled,
                stage_id,
                lane_id,
                group_key: Some(t.id.clone()),
                ui_pos: None,
                needs,
                repo_binding,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: build_steps,
                artifacts: primary_exports,
            });
        }

        // 旧版附属产物（如移动端 WGT 更新包）迁移为 2 段矩阵节点（1. 构建 打包校验 → 4. 其他端部署 并行发布）。
        if let Some(ref extra_label) = t.extra_label {
            let wgt_group = format!("{}-wgt", t.id);
            let wgt_build_id = format!("{}-wgt-build", t.id);
            let wgt_publish_id = format!("{}-wgt-publish", t.id);
            let (mut wgt_build_steps, wgt_publish_steps) = build_wgt_split_steps(
                &wgt_build_id,
                &t.deploy_target_key,
                &t.label,
                Some("api-default"),
            );
            if !t.extra_build_cmd.is_empty()
                && let Some(build_step) = wgt_build_steps.iter_mut().find(|s| s.id == "build")
                && let StepKind::Command(ref mut cmd) = build_step.kind
            {
                cmd.argv = t.extra_build_cmd.clone();
            }
            if !t.extra_artifact_path.trim().is_empty()
                && let Some(pack_step) = wgt_build_steps.iter_mut().find(|s| s.id == "pack")
                && let StepKind::ArchivePack(ref mut pk) = pack_step.kind
            {
                pk.source_path = t.extra_artifact_path.clone();
            }
            let wgt_pub_needs = vec![JobDependency {
                job_id: wgt_build_id.clone(),
                trigger: DependencyTrigger::OnSuccess,
            }];
            jobs.push(JobSpec {
                id: wgt_build_id,
                name: format!("{} · {extra_label} · 打包", t.label),
                enabled: t.extra_enabled,
                stage_id: Some("build".into()),
                lane_id: Some("wgt-build".into()),
                group_key: Some(wgt_group.clone()),
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: Some(RepoBinding {
                    repo_rel: t.repo_rel.clone(),
                    dev_branch: t.dev_branch.clone(),
                    remote_name: t.remote_name.clone(),
                    reusable_deploy_dir: t.reusable_deploy_dir.clone(),
                    pull_before_build: t.pull_before_primary_build,
                    dirty_policy: t.dirty_branch_policy.map(dirty_v1_to_v2),
                }),
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: wgt_build_steps,
                artifacts: vec![ArtifactExportSpec {
                    name: "wgt".into(),
                    path: "${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}-${{ version.name }}.wgt"
                        .into(),
                }],
            });
            jobs.push(JobSpec {
                id: wgt_publish_id,
                name: format!("{} · {extra_label} · 发布", t.label),
                enabled: t.extra_enabled,
                stage_id: Some("deploy-other".into()),
                lane_id: Some("wgt-publish".into()),
                group_key: Some(wgt_group),
                ui_pos: None,
                needs: wgt_pub_needs,
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: wgt_publish_steps,
                artifacts: Vec::new(),
            });
        }
    }

    auto_layout_pipeline_with_stages(&stages, &mut jobs);
    let lanes = vec![
        PipelineLane {
            id: "build".into(),
            name: "并行构建与上传".into(),
            order: 0,
        },
        PipelineLane {
            id: "upload".into(),
            name: "独立上传".into(),
            order: 1,
        },
        PipelineLane {
            id: "deploy-infra".into(),
            name: "基础设施部署".into(),
            order: 2,
        },
        PipelineLane {
            id: "deploy-backend".into(),
            name: "后端优先部署".into(),
            order: 3,
        },
        PipelineLane {
            id: "deploy-frontend".into(),
            name: "前端并行部署".into(),
            order: 4,
        },
        PipelineLane {
            id: "wgt-build".into(),
            name: "更新包打包 (WGT)".into(),
            order: 5,
        },
        PipelineLane {
            id: "wgt-publish".into(),
            name: "更新包发布 (WGT)".into(),
            order: 6,
        },
        PipelineLane {
            id: "post".into(),
            name: "后置任务".into(),
            order: 7,
        },
    ];

    CicdWorkspaceConfigV2 {
        revision: None,
        library: Default::default(),
        schema_version: 2,
        runner: RunnerConfig {
            build_jobs: v1.resources.build_jobs,
            upload_jobs: v1.resources.upload_jobs,
            deploy_jobs: 4,
            build_workers: v1.resources.build_workers,
            node_heap_mb: v1.resources.node_heap_mb,
            jvm_heap_mb: v1.resources.jvm_heap_mb,
            background_nice: v1.resources.background_nice,
            use_cache: v1.resources.use_cache || v1.cache_enabled,
            log_dir: v1.log_dir.clone(),
            artifact_dir: v1.artifact_dir.clone(),
            deploy_repos_root: v1.deploy_repos_root.clone(),
            keep_runs: v1.keep_runs,
            keep_logs: v1.keep_logs,
            pull_before_primary_build: v1.pull_before_primary_build,
            fail_fast: v1.fail_fast,
            dirty_branch_policy: dirty_v1_to_v2(v1.dirty_branch_policy),
            allow_ci_git_push: false,
            toolchain: toolchain_v1_to_v2(&v1.toolchain),
        },
        environments,
        pipelines: vec![PipelineSpec {
            id: "main".into(),
            name: "默认发布流水线".into(),
            description: Some("由 v1 配置自动迁移生成的显式 DAG 流水线".into()),
            fail_fast: v1.fail_fast,
            inputs: Vec::new(),
            lanes,
            stages,
            jobs,
        }],
        active_pipeline_id: Some("main".into()),
        external_bash_scripts: v1.external_bash_scripts.clone(),
    }
}

/// 将 v2 配置投影回 v1 兼容视图（供遗留只读消费者如 `git.rs`、旧抽屉与 `bash_parser` 复用）。
pub fn project_v2_to_v1(v2: &CicdWorkspaceConfigV2) -> CicdWorkspaceConfig {
    let environments: Vec<DeployEnv> = v2
        .environments
        .iter()
        .map(|e| {
            let server = e.first_ssh().map(|(_, s)| ssh_v2_to_v1(s));
            let local_script = e.connections.iter().find_map(|c| match &c.kind {
                ConnectionKind::LocalScript(l) => Some(l),
                _ => None,
            });
            DeployEnv {
                id: e.id.clone(),
                name: e.name.clone(),
                production: e.production,
                config_path: e.credentials_file.clone(),
                require_0600: e.require_0600,
                deploy_script: local_script.map(|l| l.script_path.clone()),
                deploy_args: local_script
                    .map(|l| l.default_args.clone())
                    .unwrap_or_default(),
                server,
            }
        })
        .collect();

    let mut targets = Vec::new();
    if let Some(pipe) = v2.active_pipeline() {
        let mut grouped: BTreeMap<String, Vec<&JobSpec>> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for j in &pipe.jobs {
            if j.id.ends_with("-wgt")
                || j.id.contains("-wgt-")
                || j.group_key.as_deref().is_some_and(|g| g.ends_with("-wgt"))
            {
                continue;
            }
            let key = j
                .group_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    j.id.strip_suffix("-build")
                        .or_else(|| j.id.strip_suffix("-upload"))
                        .or_else(|| j.id.strip_suffix("-deploy"))
                        .unwrap_or(&j.id)
                        .to_owned()
                });
            if !grouped.contains_key(&key) {
                order.push(key.clone());
            }
            grouped.entry(key).or_default().push(j);
        }
        for key in order {
            let Some(members) = grouped.get(&key) else {
                continue;
            };
            let Some(primary_job) = members.iter().copied().find(|j| j.repo_binding.is_some())
            else {
                continue;
            };
            let Some(ref rb) = primary_job.repo_binding else {
                continue;
            };
            let mut build_cmd = Vec::new();
            let mut pre_build_cmd = Vec::new();
            let mut artifact_path = String::new();
            let mut verify_archive = false;
            let mut deploy_target_key = key.clone();
            let mut remote_dest_path = None;
            let mut remote_script_override = None;
            let mut remote_script_args_override = Vec::new();
            let mut post_deploy_health_url = None;
            let mut package_as_zip = false;
            let mut verify_required_entry = None;
            let mut verify_entry_pattern = None;
            let mut forbid_symlinks = false;
            let mut use_build_cache = false;
            let mut workers_override = None;
            let mut node_heap_override_mb = None;
            let mut background_io_override = None;
            let mut deploy_lane: Option<&str> = primary_job.lane_id.as_deref();
            let mut deploy_deps: Vec<String> = Vec::new();
            for j in members {
                if matches!(
                    j.lane_id.as_deref(),
                    Some(
                        "deploy-infra"
                            | "deploy-backend"
                            | "deploy-frontend"
                            | "infra"
                            | "backend"
                            | "frontend"
                            | "post"
                    )
                ) {
                    deploy_lane = j.lane_id.as_deref();
                }
                for d in &j.needs {
                    if !members.iter().any(|m| m.id == d.job_id) {
                        deploy_deps.push(d.job_id.clone());
                    }
                }
                for st in &j.steps {
                    match &st.kind {
                        StepKind::Command(c) => {
                            if !st.enabled {
                                continue;
                            }
                            // 显式依赖安装与构建分步时，兼容摘要优先保留真正构建的参数和缓存。
                            if build_cmd.is_empty()
                                || (super::super::process::is_install(&build_cmd)
                                    && !super::super::process::is_install(&c.argv))
                            {
                                build_cmd = c.argv.clone();
                                pre_build_cmd = c.pre_cmd.clone();
                                use_build_cache = c.use_cache;
                                workers_override = c.workers_override;
                                node_heap_override_mb = c.node_heap_override_mb;
                                background_io_override = c.background_io_override;
                                if artifact_path.is_empty()
                                    && let Some(ref cp) = c.cache_artifact_path
                                {
                                    artifact_path = cp.clone();
                                }
                            }
                        }
                        StepKind::ArchivePack(pk) => {
                            if pk.format == ArchiveFormat::Zip {
                                package_as_zip = true;
                                artifact_path = pk.source_path.clone();
                                forbid_symlinks |= pk.forbid_symlinks;
                            }
                        }
                        StepKind::ArtifactVerify(vf) => {
                            verify_archive = vf.check_archive;
                            forbid_symlinks |= vf.forbid_symlinks;
                            verify_required_entry = vf.required_entry.clone();
                            verify_entry_pattern = vf.entry_pattern.clone();
                            if artifact_path.is_empty() && !vf.artifact_path.starts_with("${{") {
                                artifact_path = vf.artifact_path.clone();
                            }
                        }
                        StepKind::SshExec(sx) => {
                            if !sx.target_key.trim().is_empty() {
                                deploy_target_key = sx.target_key.clone();
                            }
                            remote_dest_path = sx.remote_dest_path.clone();
                            remote_script_override = sx.remote_script_override.clone();
                            remote_script_args_override = sx.remote_script_args.clone();
                            post_deploy_health_url = sx.post_deploy_health_url.clone();
                        }
                        _ => {}
                    }
                }
            }
            let base_label = primary_job
                .name
                .strip_suffix(" · 构建上传")
                .or_else(|| primary_job.name.strip_suffix(" · 构建"))
                .unwrap_or(&primary_job.name)
                .to_owned();
            let enabled = members.iter().any(|j| j.enabled);
            targets.push(CicdTargetConfig {
                id: key,
                label: base_label,
                repo_rel: rb.repo_rel.clone(),
                enabled,
                build_cmd,
                artifact_path,
                verify_archive,
                extra_label: None,
                extra_enabled: false,
                extra_requires_primary: true,
                extra_build_cmd: Vec::new(),
                extra_artifact_path: String::new(),
                deploy_target_key,
                deploy_cmd_override: Vec::new(),
                dev_branch: rb.dev_branch.clone(),
                remote_name: rb.remote_name.clone(),
                reusable_deploy_dir: rb.reusable_deploy_dir.clone(),
                package_as_zip,
                verify_required_entry,
                verify_entry_pattern,
                forbid_symlinks,
                use_build_cache,
                workers_override,
                node_heap_override_mb,
                background_io_override,
                remote_dest_path,
                remote_script_override,
                remote_script_args_override,
                post_deploy_health_url,
                pull_before_primary_build: rb.pull_before_build,
                pre_build_cmd,
                dirty_branch_policy: rb.dirty_policy.map(dirty_v2_to_v1),
                deploy_stage: match deploy_lane {
                    Some("infra") | Some("deploy-infra") => DeployStage::Infra,
                    Some("backend") | Some("deploy-backend") => DeployStage::Backend,
                    Some("frontend") | Some("deploy-frontend") => DeployStage::Frontend,
                    Some("post") => DeployStage::Post,
                    _ => DeployStage::Auto,
                },
                deploy_order: 0,
                deploy_depends_on: deploy_deps,
                build_depends_on: Vec::new(),
            });
        }
    }

    CicdWorkspaceConfig {
        schema_version: 1,
        environments,
        targets,
        resources: super::super::CicdResources {
            build_jobs: v2.runner.build_jobs,
            upload_jobs: v2.runner.upload_jobs,
            build_workers: v2.runner.build_workers,
            node_heap_mb: v2.runner.node_heap_mb,
            jvm_heap_mb: v2.runner.jvm_heap_mb,
            background_nice: v2.runner.background_nice,
            use_cache: v2.runner.use_cache,
        },
        log_dir: v2.runner.log_dir.clone(),
        artifact_dir: v2.runner.artifact_dir.clone(),
        deploy_repos_root: v2.runner.deploy_repos_root.clone(),
        keep_runs: v2.runner.keep_runs,
        keep_logs: v2.runner.keep_logs,
        cache_enabled: v2.runner.use_cache,
        external_bash_scripts: v2.external_bash_scripts.clone(),
        toolchain: toolchain_v2_to_v1(&v2.runner.toolchain),
        pull_before_primary_build: v2.runner.pull_before_primary_build,
        fail_fast: v2.runner.fail_fast,
        dirty_branch_policy: dirty_v2_to_v1(v2.runner.dirty_branch_policy),
        enforce_backend_before_frontend: false,
    }
}

/// 将历史 v1 `CicdRunRecord` 只读投影为 v2 `RunRecordV2`，确保历史记录无缝回放。
pub fn project_run_v1_to_v2(r: &CicdRunRecord) -> RunRecordV2 {
    let jobs = r
        .targets
        .iter()
        .map(|t: &TargetRunRecord| {
            let status = match t.stage {
                TargetStage::Pending => JobStatus::Pending,
                TargetStage::Preflight
                | TargetStage::Building
                | TargetStage::Verifying
                | TargetStage::Uploading
                | TargetStage::Uploaded
                | TargetStage::Deploying => {
                    if r.cancelled {
                        JobStatus::Cancelled
                    } else if r.passed {
                        JobStatus::Passed
                    } else {
                        JobStatus::Skipped
                    }
                }
                TargetStage::Passed => JobStatus::Passed,
                TargetStage::Failed => JobStatus::Failed,
                TargetStage::Skipped => JobStatus::Skipped,
                TargetStage::Cancelled => JobStatus::Cancelled,
            };
            let mut steps = Vec::new();
            if let Some(ref lp) = t.build_log_path {
                steps.push(StepRunRecord {
                    delivery: None,
                    http: None,
                    id: "build".into(),
                    name: "构建".into(),
                    kind_label: "命令执行".into(),
                    status: if t.failed_stage == Some(TargetStage::Building) {
                        StepStatus::Failed
                    } else {
                        StepStatus::Passed
                    },
                    elapsed_ms: 0,
                    error: if t.failed_stage == Some(TargetStage::Building) {
                        t.error.clone()
                    } else {
                        None
                    },
                    log_path: Some(lp.clone()),
                    outputs_public: BTreeMap::new(),
                    exit_code: None,
                });
            }
            if let Some(ref lp) = t.upload_log_path {
                steps.push(StepRunRecord {
                    delivery: None,
                    http: None,
                    id: "upload".into(),
                    name: "SSH 上传".into(),
                    kind_label: "SSH 上传".into(),
                    status: if t.failed_stage == Some(TargetStage::Uploading) {
                        StepStatus::Failed
                    } else {
                        StepStatus::Passed
                    },
                    elapsed_ms: 0,
                    error: if t.failed_stage == Some(TargetStage::Uploading) {
                        t.error.clone()
                    } else {
                        None
                    },
                    log_path: Some(lp.clone()),
                    outputs_public: BTreeMap::new(),
                    exit_code: None,
                });
            }
            if let Some(ref lp) = t.cd_log_path {
                steps.push(StepRunRecord {
                    delivery: None,
                    http: None,
                    id: "deploy".into(),
                    name: "远端部署".into(),
                    kind_label: "SSH 执行".into(),
                    status: if t.cd_exit_code.is_some_and(|c| c != 0)
                        || t.failed_stage == Some(TargetStage::Deploying)
                    {
                        StepStatus::Failed
                    } else {
                        StepStatus::Passed
                    },
                    elapsed_ms: 0,
                    error: if t.failed_stage == Some(TargetStage::Deploying) {
                        t.error.clone()
                    } else {
                        None
                    },
                    log_path: Some(lp.clone()),
                    outputs_public: BTreeMap::new(),
                    exit_code: t.cd_exit_code,
                });
            }
            let artifacts = t
                .artifact_resolved
                .as_ref()
                .map(|p| {
                    let bytes = t.artifact_bytes.unwrap_or(0);
                    vec![ArtifactRecord {
                        name: "primary".into(),
                        path: p.clone(),
                        bytes,
                        size_kb: bytes.div_ceil(1024),
                        sha256: t.artifact_sha256.clone(),
                        md5: None,
                    }]
                })
                .unwrap_or_default();
            JobRunRecord {
                id: t.id.clone(),
                name: t.label.clone(),
                repo_rel: t.repo_rel.clone(),
                source_label: t.source_label.clone(),
                branch: t.branch.clone(),
                commit_oid: t.commit_oid.clone(),
                dirty: t.dirty,
                status,
                elapsed_ms: t.elapsed_ms,
                error: t.error.clone(),
                failed_step_id: t.failed_stage.map(|s| match s {
                    TargetStage::Building => "build".into(),
                    TargetStage::Uploading => "upload".into(),
                    TargetStage::Deploying => "deploy".into(),
                    _ => "checkout".into(),
                }),
                cache_hit: t.cache_hit,
                log_path: t
                    .cd_log_path
                    .clone()
                    .or_else(|| t.upload_log_path.clone())
                    .or_else(|| t.build_log_path.clone()),
                artifacts,
                steps,
                outputs_public: BTreeMap::new(),
                base_dev_oid: t.base_dev_oid.clone(),
                release_branch: t.release_branch.clone(),
                included_commits: t.included_commits.clone(),
                dropped_commits: t.dropped_commits.clone(),
            }
        })
        .collect();
    RunRecordV2 {
        origin: Default::default(),
        schema_version: 2,
        run_id: r.run_id.clone(),
        pipeline_id: "main".into(),
        pipeline_name: "默认发布流水线".into(),
        started_at: r.started_at.clone(),
        env_id: r.env_id.clone(),
        env_name: r.env_name.clone(),
        mode_key: r.mode.key().into(),
        mode_label: r.mode.label().into(),
        passed: r.passed,
        cancelled: r.cancelled,
        jobs,
        log_tail: r.log_tail.clone(),
        log_dir: r.log_dir.clone(),
        run_log_path: r.run_log_path.clone(),
        artifact_dir: r.artifact_dir.clone(),
    }
}

/// 将 v2 `RunRecordV2` 投影回 v1 `CicdRunRecord` 摘要（用于旧日志/总览兼容）。
pub fn project_run_v2_to_v1(r: &RunRecordV2) -> CicdRunRecord {
    let mode = match r.mode_key.as_str() {
        "dry_run" => CicdRunMode::DryRun,
        "build_only" => CicdRunMode::BuildOnly,
        "deploy_only" => CicdRunMode::DeployOnly,
        _ => CicdRunMode::BuildAndDeploy,
    };
    let targets = r
        .jobs
        .iter()
        .map(|j| {
            let stage = match j.status {
                JobStatus::Pending | JobStatus::WaitingApproval => TargetStage::Pending,
                JobStatus::Running => TargetStage::Building,
                JobStatus::Passed => TargetStage::Passed,
                JobStatus::Failed => TargetStage::Failed,
                JobStatus::Skipped => TargetStage::Skipped,
                JobStatus::Cancelled => TargetStage::Cancelled,
            };
            let primary = j.artifacts.first();
            TargetRunRecord {
                id: j.id.clone(),
                repo_rel: j.repo_rel.clone(),
                label: j.name.clone(),
                source_label: j.source_label.clone(),
                branch: j.branch.clone(),
                commit_oid: j.commit_oid.clone(),
                dirty: j.dirty,
                stage,
                artifact_resolved: primary.map(|a| a.path.clone()),
                artifact_bytes: primary.map(|a| a.bytes),
                artifact_sha256: primary.and_then(|a| a.sha256.clone()),
                elapsed_ms: j.elapsed_ms,
                error: j.error.clone(),
                build_log_path: j
                    .steps
                    .iter()
                    .find(|s| s.id == "build")
                    .and_then(|s| s.log_path.clone())
                    .or_else(|| j.log_path.clone()),
                upload_log_path: j
                    .steps
                    .iter()
                    .find(|s| s.id == "upload")
                    .and_then(|s| s.log_path.clone()),
                cd_log_path: j
                    .steps
                    .iter()
                    .find(|s| s.id == "deploy")
                    .and_then(|s| s.log_path.clone()),
                cd_exit_code: j
                    .steps
                    .iter()
                    .find(|s| s.id == "deploy")
                    .and_then(|s| s.exit_code),
                cache_hit: j.cache_hit,
                base_dev_oid: j.base_dev_oid.clone(),
                release_branch: j.release_branch.clone(),
                included_commits: j.included_commits.clone(),
                dropped_commits: j.dropped_commits.clone(),
                ..Default::default()
            }
        })
        .collect();
    CicdRunRecord {
        run_id: r.run_id.clone(),
        started_at: r.started_at.clone(),
        env_id: r.env_id.clone(),
        env_name: r.env_name.clone(),
        mode,
        passed: r.passed,
        cancelled: r.cancelled,
        targets,
        log_tail: r.log_tail.clone(),
        log_dir: r.log_dir.clone(),
        run_log_path: r.run_log_path.clone(),
        artifact_dir: r.artifact_dir.clone(),
    }
}

impl LocalRegistry {
    /// 纯读取。仅文件确实不存在时允许首次初始化，不在查询或预览中备份或迁移落盘。
    pub fn load_cicd_config_v2(&self, key: WorkspaceKey) -> io::Result<CicdWorkspaceConfigV2> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let path = dir.join("cicd-config.json");
        if !path.try_exists()? && !path.is_symlink() {
            return Ok(Default::default());
        }
        if !path.symlink_metadata()?.is_file() {
            return Err(io::Error::other("CI/CD 配置不是普通文件"));
        }
        let raw = fs::read(&path)?;
        let mut cfg = super::settings::decode(&raw)?;
        cfg.revision = Some(super::settings::digest(&raw));
        Ok(cfg)
    }

    /// 兼容旧入口，写入同样执行版本比较与原子保存。
    pub fn save_cicd_config_v2(
        &self,
        key: WorkspaceKey,
        cfg: &CicdWorkspaceConfigV2,
    ) -> io::Result<()> {
        self.persist_cicd_checked(key, cfg).map(|_| ())
    }

    /// 桌面与 MCP 共享的写入入口。持锁复核磁盘前像，提交后重新读取。
    pub fn persist_cicd_checked(
        &self,
        key: WorkspaceKey,
        cfg: &CicdWorkspaceConfigV2,
    ) -> io::Result<String> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let _guard = crate::cicd::DirLockGuard::acquire(dir.join("cicd-config.lock"))?;
        let old = self.load_cicd_config_v2(key)?;
        if old.revision != cfg.revision {
            return Err(io::Error::other(
                "CI/CD 配置已变化，请保留草稿并重新载入比对",
            ));
        }
        super::settings::validate(cfg)?;
        let path = dir.join("cicd-config.json");
        let mut new = serde_json::to_value(cfg).map_err(io::Error::other)?;
        if let Some(rev) = &old.revision {
            let raw = fs::read(&path)?;
            if super::settings::digest(&raw) != *rev {
                return Err(io::Error::other("保存时检测到外部变更"));
            }
            let value: serde_json::Value =
                serde_json::from_slice(&raw).map_err(io::Error::other)?;
            if value["schema_version"] == 2 {
                super::settings::retain_unknown(
                    &value,
                    &serde_json::to_value(&old).map_err(io::Error::other)?,
                    &mut new,
                );
            }
            let backup = if value["schema_version"] == 2 {
                "cicd-config.previous.json"
            } else {
                "cicd-config.v1.bak.json"
            };
            write_json(&dir.join(backup), &value, true)?;
        }
        if self.load_cicd_config_v2(key)?.revision != cfg.revision {
            return Err(io::Error::other("写入前版本冲突"));
        }
        write_json(&path, &new, old.revision.is_some())?;
        let saved = self.load_cicd_config_v2(key)?;
        if serde_json::to_value(&saved).map_err(io::Error::other)?
            != serde_json::to_value(cfg).map_err(io::Error::other)?
        {
            return Err(io::Error::other(
                "CI/CD 配置写后核验失败，请查看前一版本备份",
            ));
        }
        saved
            .revision
            .ok_or_else(|| io::Error::other("缺少保存后的配置版本"))
    }

    /// 单次读取 `cicd-runs.json` 与 `cicd-runs-v2.json`，返回 `(v1_runs, v2_runs)`（最多 30 条）。
    pub fn load_cicd_runs_both(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<(Vec<CicdRunRecord>, Vec<RunRecordV2>)> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut v2_runs = if dir.join("cicd-runs-v2.json").try_exists()? {
            read_json::<Vec<RunRecordV2>>(&dir.join("cicd-runs-v2.json"))?
        } else {
            Vec::new()
        };
        let v1_runs = self.load_cicd_runs(key).unwrap_or_default();
        let seen_ids: BTreeSet<String> = v2_runs.iter().map(|r| r.run_id.clone()).collect();
        for r in &v1_runs {
            if !seen_ids.contains(&r.run_id) {
                v2_runs.push(project_run_v1_to_v2(r));
            }
        }
        v2_runs.truncate(30);
        Ok((v1_runs, v2_runs))
    }

    /// 读取本区最近 CI/CD v2 运行记录（自动兼容并合并历史 v1 记录，最多 30 条）。
    pub fn load_cicd_runs_v2(&self, key: WorkspaceKey) -> io::Result<Vec<RunRecordV2>> {
        self.load_cicd_runs_both(key).map(|(_, v2)| v2)
    }

    /// 追加一条 v2 运行记录并保留最近 30 条（仅写入 `cicd-runs-v2.json`，保留历史 `cicd-runs.json` 只读兼容读取）。
    pub fn append_cicd_run_v2(&self, key: WorkspaceKey, mut rec: RunRecordV2) -> io::Result<()> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let _guard = crate::cicd::DirLockGuard::acquire(dir.join("cicd-runs.lock"))?;
        if rec.log_tail.len() > 1000 {
            let drop_n = rec.log_tail.len() - 1000;
            rec.log_tail.drain(..drop_n);
        }
        let mut runs = if dir.join("cicd-runs-v2.json").try_exists()? {
            read_json::<Vec<RunRecordV2>>(&dir.join("cicd-runs-v2.json"))?
        } else {
            Vec::new()
        };
        runs.insert(0, rec);
        runs.truncate(30);
        write_json(&dir.join("cicd-runs-v2.json"), &runs, true)?;
        Ok(())
    }

    /// 按 `RunnerConfig` 解析本区 `(日志根目录, 产物根目录, 缓存根目录)`。
    pub fn resolve_cicd_dirs_v2(
        &self,
        key: WorkspaceKey,
        runner: &RunnerConfig,
    ) -> (PathBuf, PathBuf, PathBuf) {
        let log_root = runner
            .log_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cicd_log_root(key));
        let artifact_root = runner
            .artifact_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cicd_artifact_root(key));
        let cache_root = self.cicd_cache_root(key);
        (log_root, artifact_root, cache_root)
    }
}
