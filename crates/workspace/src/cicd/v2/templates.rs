//! 通用节点模板库：支持 Java 服务、Web 静态前端、移动端 H5、完整 9 步 WGT OTA 热更新包、
//! Rust/Go 二进制、HTTP Webhook、自定义命令与人工审批闸门。
//! 全模块零客户名、零固定域名、零硬编码账号。

use super::super::{DeployStage, bash_parser, config::CicdWorkspaceConfig};
use gitspace_domain::cicd::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// 可新建的通用 DAG 节点模板类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobTemplateKind {
    /// 细粒度：构建与 SSH 上传（CI + 上传暂存，推荐第 1 波并行）。
    BuildAndUpload,
    /// 细粒度：远端 SSH 部署（CD + 健康检查，无仓节点）。
    RemoteSshDeploy,
    /// 细粒度：独立 SSH 上传（3 段式中间节点，无仓节点）。
    SshUploadOnly,
    /// 细粒度：WGT 打包与校验（步骤 1–5，第 1 波并行）。
    UniAppWgtBuild,
    /// 细粒度：WGT 鉴权上传通知发布（步骤 6–9，无仓节点，第 3 波并行）。
    UniAppWgtPublish,
    /// Java Maven 后端服务（单节点复合：JAR 上传与远端部署）。
    JavaMavenService,
    /// Web 静态前端（单节点复合：构建、打 ZIP、校验 `index.html` 与远端部署）。
    WebFrontendStatic,
    /// uni-app 移动端 H5（单节点复合：构建 `dist.zip`、校验与远端部署）。
    UniAppH5,
    /// uni-app 移动端 WGT 热更新包（单节点 9 步闭环，默认关闭版本升位与自动推送）。
    UniAppWgtOta,
    /// Rust / Go 二进制构建与部署。
    NativeBinary,
    /// 通用 HTTP API / Webhook 调用节点（无需绑定仓库）。
    HttpWebhookTask,
    /// 通用本地命令节点。
    CustomCommand,
    /// 人工审批闸门节点。
    ApprovalGate,
}

impl JobTemplateKind {
    /// 全部可选模板清单（供画布「+ 添加节点」下拉菜单使用）。
    pub const ALL: [Self; 13] = [
        Self::BuildAndUpload,
        Self::RemoteSshDeploy,
        Self::SshUploadOnly,
        Self::UniAppWgtBuild,
        Self::UniAppWgtPublish,
        Self::JavaMavenService,
        Self::WebFrontendStatic,
        Self::UniAppH5,
        Self::UniAppWgtOta,
        Self::NativeBinary,
        Self::HttpWebhookTask,
        Self::CustomCommand,
        Self::ApprovalGate,
    ];

    /// 中文模板名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::BuildAndUpload => "构建与上传 (CI + SSH 上传)",
            Self::RemoteSshDeploy => "远端 SSH 部署 (CD)",
            Self::SshUploadOnly => "SSH 独立上传 (3段式)",
            Self::UniAppWgtBuild => "WGT 打包校验 (5步)",
            Self::UniAppWgtPublish => "WGT 接口发布 (4步)",
            Self::JavaMavenService => "后端服务 (Maven/JAR)",
            Self::WebFrontendStatic => "Web 前端静态包",
            Self::UniAppH5 => "移动端 H5 (uni-app)",
            Self::UniAppWgtOta => "移动端更新包 (WGT 9步闭环)",
            Self::NativeBinary => "原生二进制 (Rust/Go)",
            Self::HttpWebhookTask => "HTTP / Webhook 通知",
            Self::CustomCommand => "自定义命令节点",
            Self::ApprovalGate => "人工审批闸门",
        }
    }

    /// 短说明。
    pub fn description(self) -> &'static str {
        match self {
            Self::BuildAndUpload => "检出 → 构建 → 校验 → SSH 上传（第 1 波并行执行）",
            Self::RemoteSshDeploy => "无仓独立节点，读取上游 remote_staged 执行远端部署与健康检查",
            Self::SshUploadOnly => "无仓独立节点，仅将上游构建产物上传至远端暂存目录",
            Self::UniAppWgtBuild => "检出 → 可选升位(默认关) → App 构建 → manifest 清洗打包 → 校验",
            Self::UniAppWgtPublish => "无仓独立节点，等待网关就绪并执行鉴权/上传/通知/发布回查",
            Self::JavaMavenService => "检出 → Maven 打包 → JAR 校验 → SSH 上传与重启部署",
            Self::WebFrontendStatic => "检出 → 前端构建 → ZIP 打包 → index.html 校验 → SSH 部署",
            Self::UniAppH5 => "检出 → H5 构建 → ZIP 校验 → SSH 上传与部署",
            Self::UniAppWgtOta => {
                "检出 → 可选升位(默认关) → App 构建 → manifest 清洗打包 → 回读校验 → 鉴权/上传/通知/回查"
            }
            Self::NativeBinary => "检出 → release 构建 → 产物校验 → SSH 上传与部署",
            Self::HttpWebhookTask => "无仓独立节点，发送 HTTP 请求并校验响应业务码",
            Self::CustomCommand => "执行任意结构化命令 argv",
            Self::ApprovalGate => "正式环境发布前的人工确认暂停节点",
        }
    }
}

/// 构造唯一安全的 ID 片段。
fn safe_id(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = s.trim_matches('-');
    if trimmed.is_empty() {
        "job".into()
    } else {
        trimmed.to_owned()
    }
}

/// 构造标准化步骤的便捷函数。
fn step(id: &str, name: &str, enabled: bool, phase: StepPhase, kind: StepKind) -> StepSpec {
    StepSpec {
        id: id.into(),
        name: name.into(),
        enabled,
        phase,
        condition: None,
        continue_on_error: false,
        timeout_secs: None,
        kind,
    }
}

/// 按模板构造一个完整、开箱可编辑且 Fail-Closed 的 DAG 节点。
pub fn build_job_from_template(
    template: JobTemplateKind,
    job_id: &str,
    job_name: &str,
    repo_rel: Option<&str>,
    ssh_conn_id: &str,
    http_conn_id: &str,
) -> JobSpec {
    let id = safe_id(job_id);
    let binding = repo_rel.map(|r| RepoBinding {
        repo_rel: r.to_owned(),
        dev_branch: None,
        remote_name: "origin".into(),
        reusable_deploy_dir: None,
        pull_before_build: None,
        dirty_policy: None,
    });
    let deploy_key = repo_rel.map(safe_id).unwrap_or_else(|| id.clone());
    let group_key = Some(id.clone());

    match template {
        JobTemplateKind::BuildAndUpload => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("build".into()),
            lane_id: Some("build".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: binding,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                step(
                    "checkout",
                    "Git 检出",
                    true,
                    StepPhase::Preflight,
                    StepKind::GitCheckout(GitCheckoutStep::default()),
                ),
                step(
                    "build",
                    "构建",
                    true,
                    StepPhase::Build,
                    StepKind::Command(CommandStep {
                        argv: vec!["pnpm".into(), "run".into(), "build".into()],
                        ..Default::default()
                    }),
                ),
                step(
                    "verify",
                    "制品校验",
                    true,
                    StepPhase::Verify,
                    StepKind::ArtifactVerify(ArtifactVerifyStep {
                        artifact_path: "dist/build/dist.zip".into(),
                        check_archive: true,
                        artifact_name: Some("primary".into()),
                        ..Default::default()
                    }),
                ),
                step(
                    "upload",
                    "SSH 上传制品",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshUpload(SshUploadStep {
                        connection_id: ssh_conn_id.into(),
                        local_path: "${{ steps.verify.artifacts.primary.path }}".into(),
                        remote_staging_name: None,
                    }),
                ),
            ],
            artifacts: vec![ArtifactExportSpec {
                name: "primary".into(),
                path: "dist/build/dist.zip".into(),
            }],
        },
        JobTemplateKind::RemoteSshDeploy => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("deploy-other".into()),
            lane_id: Some("deploy-frontend".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![step(
                "deploy",
                "远端部署与健康检查",
                true,
                StepPhase::Deploy,
                StepKind::SshExec(SshExecStep {
                    delivery: Default::default(),
                    connection_id: ssh_conn_id.into(),
                    target_key: deploy_key,
                    remote_staged_path: "${{ jobs.<upstream-build>.outputs.remote_staged }}".into(),
                    remote_dest_path: None,
                    remote_script_override: None,
                    remote_script_args: Vec::new(),
                    fallback_local_path: None,
                    post_deploy_health_url: None,
                }),
            )],
            artifacts: Vec::new(),
        },
        JobTemplateKind::SshUploadOnly => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("upload".into()),
            lane_id: Some("upload".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![step(
                "upload",
                "SSH 上传制品",
                true,
                StepPhase::Deploy,
                StepKind::SshUpload(SshUploadStep {
                    connection_id: ssh_conn_id.into(),
                    local_path: "${{ jobs.<upstream-build>.artifacts.primary.path }}".into(),
                    remote_staging_name: None,
                }),
            )],
            artifacts: Vec::new(),
        },
        JobTemplateKind::UniAppWgtBuild => {
            let api_conn = (!http_conn_id.is_empty()).then_some(http_conn_id);
            let (build_steps, _) = build_wgt_split_steps(&id, &id, job_name, api_conn);
            JobSpec {
                id,
                name: job_name.into(),
                enabled: false,
                stage_id: Some("build".into()),
                lane_id: Some("wgt-build".into()),
                group_key,
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: binding,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: build_steps,
                artifacts: vec![ArtifactExportSpec {
                    name: "wgt".into(),
                    path: "${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}-${{ version.name }}.wgt"
                        .into(),
                }],
            }
        }
        JobTemplateKind::UniAppWgtPublish => {
            let api_conn = (!http_conn_id.is_empty()).then_some(http_conn_id);
            let (_, publish_steps) =
                build_wgt_split_steps("<upstream-wgt-build>", &id, job_name, api_conn);
            JobSpec {
                id,
                name: job_name.into(),
                enabled: false,
                stage_id: Some("deploy-other".into()),
                lane_id: Some("wgt-publish".into()),
                group_key,
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: None,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: publish_steps,
                artifacts: Vec::new(),
            }
        }
        JobTemplateKind::JavaMavenService => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("build".into()),
            lane_id: Some("backend".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: binding,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                step(
                    "checkout",
                    "Git 检出",
                    true,
                    StepPhase::Preflight,
                    StepKind::GitCheckout(GitCheckoutStep::default()),
                ),
                step(
                    "build",
                    "Maven 构建",
                    true,
                    StepPhase::Build,
                    StepKind::Command(CommandStep {
                        argv: vec![
                            "mvn".into(),
                            "-B".into(),
                            "clean".into(),
                            "package".into(),
                            "-Dmaven.compile.fork=true".into(),
                            "-Dmaven.test.skip=true".into(),
                        ],
                        use_cache: true,
                        cache_artifact_path: Some("target/*.jar".into()),
                        ..Default::default()
                    }),
                ),
                step(
                    "verify",
                    "JAR 归档校验",
                    true,
                    StepPhase::Verify,
                    StepKind::ArtifactVerify(ArtifactVerifyStep {
                        artifact_path: "target/*.jar".into(),
                        check_archive: true,
                        artifact_name: Some("primary".into()),
                        ..Default::default()
                    }),
                ),
                step(
                    "upload",
                    "SSH 上传制品",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshUpload(SshUploadStep {
                        connection_id: ssh_conn_id.into(),
                        local_path: "${{ steps.verify.artifacts.primary.path }}".into(),
                        remote_staging_name: None,
                    }),
                ),
                step(
                    "deploy",
                    "远端部署与健康检查",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshExec(SshExecStep {
                        delivery: Default::default(),
                        connection_id: ssh_conn_id.into(),
                        target_key: deploy_key,
                        remote_staged_path: "${{ steps.upload.outputs.remote_staged }}".into(),
                        remote_dest_path: None,
                        remote_script_override: None,
                        remote_script_args: Vec::new(),
                        fallback_local_path: None,
                        post_deploy_health_url: None,
                    }),
                ),
            ],
            artifacts: vec![ArtifactExportSpec {
                name: "primary".into(),
                path: "target/*.jar".into(),
            }],
        },
        JobTemplateKind::WebFrontendStatic => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("build".into()),
            lane_id: Some("frontend".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: binding,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                step(
                    "checkout",
                    "Git 检出",
                    true,
                    StepPhase::Preflight,
                    StepKind::GitCheckout(GitCheckoutStep::default()),
                ),
                step(
                    "build",
                    "前端构建",
                    true,
                    StepPhase::Build,
                    StepKind::Command(CommandStep {
                        argv: vec!["pnpm".into(), "run".into(), "build".into()],
                        use_cache: false,
                        ..Default::default()
                    }),
                ),
                step(
                    "pack",
                    "打包 dist.zip",
                    true,
                    StepPhase::Build,
                    StepKind::ArchivePack(ArchivePackStep {
                        source_path: "dist".into(),
                        output_path: "${{ env.vars.ARTIFACT_OUT_DIR }}/dist.zip".into(),
                        format: ArchiveFormat::Zip,
                        normalize_permissions: true,
                        forbid_symlinks: false,
                        exclude_patterns: vec![".DS_Store".into(), "*/.DS_Store".into()],
                        json_transforms: Vec::new(),
                        artifact_name: "primary".into(),
                    }),
                ),
                step(
                    "verify",
                    "校验入口与压缩包",
                    true,
                    StepPhase::Verify,
                    StepKind::ArtifactVerify(ArtifactVerifyStep {
                        artifact_path: "${{ steps.pack.artifacts.primary.path }}".into(),
                        check_archive: true,
                        required_entry: Some("index.html".into()),
                        artifact_name: Some("primary".into()),
                        ..Default::default()
                    }),
                ),
                step(
                    "upload",
                    "SSH 上传前端包",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshUpload(SshUploadStep {
                        connection_id: ssh_conn_id.into(),
                        local_path: "${{ steps.verify.artifacts.primary.path }}".into(),
                        remote_staging_name: None,
                    }),
                ),
                step(
                    "deploy",
                    "远端解压发布",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshExec(SshExecStep {
                        delivery: Default::default(),
                        connection_id: ssh_conn_id.into(),
                        target_key: deploy_key,
                        remote_staged_path: "${{ steps.upload.outputs.remote_staged }}".into(),
                        remote_dest_path: None,
                        remote_script_override: None,
                        remote_script_args: Vec::new(),
                        fallback_local_path: None,
                        post_deploy_health_url: None,
                    }),
                ),
            ],
            artifacts: vec![ArtifactExportSpec {
                name: "primary".into(),
                path: "${{ env.vars.ARTIFACT_OUT_DIR }}/dist.zip".into(),
            }],
        },
        JobTemplateKind::UniAppH5 => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("build".into()),
            lane_id: Some("frontend".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: binding,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                step(
                    "checkout",
                    "Git 检出",
                    true,
                    StepPhase::Preflight,
                    StepKind::GitCheckout(GitCheckoutStep::default()),
                ),
                step(
                    "build",
                    "构建 H5",
                    true,
                    StepPhase::Build,
                    StepKind::Command(CommandStep {
                        argv: vec!["pnpm".into(), "run".into(), "build".into()],
                        ..Default::default()
                    }),
                ),
                step(
                    "verify",
                    "校验 dist.zip",
                    true,
                    StepPhase::Verify,
                    StepKind::ArtifactVerify(ArtifactVerifyStep {
                        artifact_path: "dist/build/dist.zip".into(),
                        check_archive: true,
                        artifact_name: Some("primary".into()),
                        ..Default::default()
                    }),
                ),
                step(
                    "upload",
                    "SSH 上传 H5",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshUpload(SshUploadStep {
                        connection_id: ssh_conn_id.into(),
                        local_path: "${{ steps.verify.artifacts.primary.path }}".into(),
                        remote_staging_name: None,
                    }),
                ),
                step(
                    "deploy",
                    "远端发布 H5",
                    true,
                    StepPhase::Deploy,
                    StepKind::SshExec(SshExecStep {
                        delivery: Default::default(),
                        connection_id: ssh_conn_id.into(),
                        target_key: deploy_key,
                        remote_staged_path: "${{ steps.upload.outputs.remote_staged }}".into(),
                        remote_dest_path: None,
                        remote_script_override: None,
                        remote_script_args: Vec::new(),
                        fallback_local_path: None,
                        post_deploy_health_url: None,
                    }),
                ),
            ],
            artifacts: vec![ArtifactExportSpec {
                name: "primary".into(),
                path: "dist/build/dist.zip".into(),
            }],
        },
        JobTemplateKind::UniAppWgtOta => {
            let api_conn = if http_conn_id.is_empty() {
                None
            } else {
                Some(http_conn_id.to_owned())
            };
            JobSpec {
                id: id.clone(),
                name: job_name.into(),
                // WGT 默认需要显式勾选启用或由用户配置 API 连接后运行。
                enabled: false,
                stage_id: Some("build".into()),
                lane_id: Some("mobile-ota".into()),
                group_key,
                ui_pos: None,
                needs: Vec::new(),
                repo_binding: binding,
                resource_group: None,
                condition: None,
                timeout_secs: None,
                retry: RetryPolicy::default(),
                continue_on_error: false,
                steps: build_wgt_9_steps(&id, job_name, api_conn.as_deref()),
                artifacts: vec![ArtifactExportSpec {
                    name: "wgt".into(),
                    path: "${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}-${{ version.name }}.wgt"
                        .into(),
                }],
            }
        }
        JobTemplateKind::NativeBinary => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("build".into()),
            lane_id: Some("backend".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: binding,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![
                step(
                    "checkout",
                    "Git 检出",
                    true,
                    StepPhase::Preflight,
                    StepKind::GitCheckout(GitCheckoutStep::default()),
                ),
                step(
                    "build",
                    "Release 构建",
                    true,
                    StepPhase::Build,
                    StepKind::Command(CommandStep {
                        argv: vec!["cargo".into(), "build".into(), "--release".into()],
                        ..Default::default()
                    }),
                ),
                step(
                    "verify",
                    "校验构建产物",
                    true,
                    StepPhase::Verify,
                    StepKind::ArtifactVerify(ArtifactVerifyStep {
                        artifact_path: "target/release".into(),
                        check_archive: false,
                        artifact_name: Some("primary".into()),
                        ..Default::default()
                    }),
                ),
            ],
            artifacts: Vec::new(),
        },
        JobTemplateKind::HttpWebhookTask => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("deploy-other".into()),
            lane_id: Some("post".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![step(
                "webhook",
                "发送 Webhook 请求",
                true,
                StepPhase::Deploy,
                StepKind::HttpRequest(HttpRequestStep {
                    connection_id: (!http_conn_id.is_empty()).then(|| http_conn_id.to_owned()),
                    method: "POST".into(),
                    url: String::new(),
                    body_json: Some(
                        "{\"env\":\"${{ env.id }}\",\"pipeline\":\"${{ job.name }}\"}".into(),
                    ),
                    expected_statuses: vec![200, 201, 204],
                    ..Default::default()
                }),
            )],
            artifacts: Vec::new(),
        },
        JobTemplateKind::CustomCommand => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("build".into()),
            lane_id: None,
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: binding,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![step(
                "run",
                "执行命令",
                true,
                StepPhase::Build,
                StepKind::Command(CommandStep {
                    argv: Vec::new(),
                    ..Default::default()
                }),
            )],
            artifacts: Vec::new(),
        },
        JobTemplateKind::ApprovalGate => JobSpec {
            id,
            name: job_name.into(),
            enabled: true,
            stage_id: Some("deploy-other".into()),
            lane_id: Some("gate".into()),
            group_key,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: None,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![step(
                "approve",
                "人工确认闸门",
                true,
                StepPhase::Deploy,
                StepKind::ApprovalGate(ApprovalGateStep::default()),
            )],
            artifacts: Vec::new(),
        },
    }
}

/// 生成标准通用 9 步 WGT OTA 更新包发布流程（零客户域名或私钥硬编码）。
/// 步骤 2（版本升位与提交推送）默认关闭 (`enabled: false, auto_commit_push: false`)。
pub fn build_wgt_9_steps(
    target_key: &str,
    target_label: &str,
    api_conn_id: Option<&str>,
) -> Vec<StepSpec> {
    let conn = api_conn_id.map(str::to_owned);
    let mut auth_headers = BTreeMap::new();
    auth_headers.insert(
        "Authorization".into(),
        "Bearer ${{ steps.auth.outputs.token }}".into(),
    );

    let create_notice_body = format!(
        "{{\"targetClient\":\"${{{{ env.vars.CLIENT_TYPE_{} }}}}\",\"content\":\"{target_label} ${{{{ version.name }}}} WGT 更新\",\"showPopup\":1,\"versionTag\":\"${{{{ version.name }}}}\",\"versionCode\":${{{{ version.code }}}},\"appExtra\":{{\"updateType\":\"optional\",\"packageType\":\"wgt\",\"md5\":\"${{{{ steps.verify.artifacts.wgt.md5 }}}}\",\"fileUrl\":\"${{{{ steps.upload.outputs.file_url }}}}\",\"fileId\":\"${{{{ steps.upload.outputs.file_id }}}}\",\"fileLength\":${{{{ steps.verify.artifacts.wgt.size_kb }}}}}}}}",
        target_key.replace('-', "_").to_ascii_uppercase()
    );

    vec![
        step(
            "checkout",
            "1. Git 检出与分支校验",
            true,
            StepPhase::Preflight,
            StepKind::GitCheckout(GitCheckoutStep::default()),
        ),
        step(
            "bump",
            "2. 版本号升位 (默认关闭)",
            false,
            StepPhase::Build,
            StepKind::VersionBump(VersionBumpStep {
                file_path: "manifest.config.ts".into(),
                format: VersionFileFormat::UniAppManifestTs,
                bump_patch: true,
                bump_code: true,
                auto_commit_push: false,
                commit_message_template: "chore(release): bump ${{ job.id }} to ${{ version.name }}".into(),
            }),
        ),
        step(
            "build",
            "3. 构建 Android App 资源",
            true,
            StepPhase::Build,
            StepKind::Command(CommandStep {
                argv: vec!["pnpm".into(), "run".into(), "build:app-android".into()],
                ..Default::default()
            }),
        ),
        step(
            "pack",
            "4. 清洗 manifest 并打包 .wgt",
            true,
            StepPhase::Build,
            StepKind::ArchivePack(ArchivePackStep {
                source_path: "dist/build/app".into(),
                output_path: "${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}-${{ version.name }}.wgt".into(),
                format: ArchiveFormat::Wgt,
                normalize_permissions: true,
                forbid_symlinks: false,
                exclude_patterns: vec![
                    "manifest.json".into(),
                    "./manifest.json".into(),
                    "unpackage/*".into(),
                    "./unpackage/*".into(),
                    ".DS_Store".into(),
                    "./.DS_Store".into(),
                    "*/.DS_Store".into(),
                ],
                json_transforms: vec![ArchiveJsonTransform {
                    relative_path: "manifest.json".into(),
                    delete_paths: vec!["plus.distribute".into()],
                    required_paths: vec!["id".into(), "version.name".into(), "version.code".into()],
                }],
                artifact_name: "wgt".into(),
            }),
        ),
        step(
            "verify",
            "5. 校验 .wgt 与包内 manifest",
            true,
            StepPhase::Verify,
            StepKind::ArtifactVerify(ArtifactVerifyStep {
                artifact_path: "${{ steps.pack.artifacts.wgt.path }}".into(),
                check_archive: true,
                forbid_symlinks: false,
                required_entry: None,
                entry_pattern: None,
                archive_json_entry: Some("manifest.json".into()),
                json_assertions: vec![
                    JsonAssertion {
                        path: "plus.distribute".into(),
                        op: JsonAssertOp::NotExists,
                    },
                    JsonAssertion {
                        path: "id".into(),
                        op: JsonAssertOp::NonEmpty,
                    },
                    JsonAssertion {
                        path: "launch_path".into(),
                        op: JsonAssertOp::NonEmpty,
                    },
                    JsonAssertion {
                        path: "version.name".into(),
                        op: JsonAssertOp::Equals("${{ version.name }}".into()),
                    },
                    JsonAssertion {
                        path: "version.code".into(),
                        op: JsonAssertOp::Equals("${{ version.code }}".into()),
                    },
                ],
                compute_md5: true,
                artifact_name: Some("wgt".into()),
            }),
        ),
        step(
            "auth",
            "6. 等待网关就绪并鉴权登录",
            true,
            StepPhase::Deploy,
            StepKind::HttpRequest(HttpRequestStep {
                connection_id: conn.clone(),
                method: "POST".into(),
                url: "/api/oauth/noToken/login".into(),
                body_json: Some("{\"username\":\"${{ secrets.API_USERNAME }}\",\"password\":\"${{ secrets.API_PASSWORD }}\",\"grantType\":\"PASSWORD\"}".into()),
                expected_statuses: vec![200],
                json_assertions: vec![JsonAssertion {
                    path: "code".into(),
                    op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                }],
                extract_outputs: vec![HttpExtractOutput {
                    output_key: "token".into(),
                    json_path: "data.token".into(),
                    fallback_by_env: Default::default(),
                    secret: true,
                }],
                wait_until_ready: Some(HttpWaitPolicy {
                    max_wait_secs: 300,
                    interval_secs: 3,
                    retry_statuses: vec![0, 502, 503, 504],
                }),
                ..Default::default()
            }),
        ),
        step(
            "upload",
            "7. Multipart 上传 .wgt 包",
            true,
            StepPhase::Deploy,
            StepKind::HttpRequest(HttpRequestStep {
                connection_id: conn.clone(),
                method: "POST".into(),
                url: "/api/base/anyone/file/upload".into(),
                headers: auth_headers.clone(),
                multipart_fields: vec![
                    MultipartField {
                        name: "bucket".into(),
                        value: String::new(),
                    },
                    MultipartField {
                        name: "bizType".into(),
                        value: "DEV".into(),
                    },
                ],
                multipart_files: vec![MultipartFile {
                    name: "file".into(),
                    path: "${{ steps.verify.artifacts.wgt.path }}".into(),
                    content_type: Some("application/widget".into()),
                }],
                expected_statuses: vec![200],
                json_assertions: vec![JsonAssertion {
                    path: "code".into(),
                    op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                }],
                extract_outputs: vec![
                    HttpExtractOutput {
                        output_key: "file_id".into(),
                        json_path: "data.id".into(),
                        fallback_by_env: Default::default(),
                        secret: false,
                    },
                    HttpExtractOutput {
                        output_key: "file_url".into(),
                        json_path: "data.url".into(),
                        fallback_by_env: Default::default(),
                        secret: false,
                    },
                ],
                ..Default::default()
            }),
        ),
        step(
            "notice",
            "8. 创建更新通知",
            true,
            StepPhase::Deploy,
            StepKind::HttpRequest(HttpRequestStep {
                connection_id: conn.clone(),
                method: "POST".into(),
                url: "/api/system/defUpdateNotice".into(),
                headers: auth_headers.clone(),
                body_json: Some(create_notice_body),
                expected_statuses: vec![200],
                json_assertions: vec![JsonAssertion {
                    path: "code".into(),
                    op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                }],
                extract_outputs: vec![HttpExtractOutput {
                    output_key: "notice_id".into(),
                    json_path: "data.id".into(),
                    fallback_by_env: Default::default(),
                    secret: false,
                }],
                ..Default::default()
            }),
        ),
        step(
            "publish_verify",
            "9. 发布更新通知并校验响应",
            true,
            StepPhase::Deploy,
            StepKind::HttpRequest(HttpRequestStep {
                connection_id: conn,
                method: "POST".into(),
                url: "/api/system/defUpdateNotice/publish/${{ steps.notice.outputs.notice_id }}".into(),
                headers: auth_headers,
                expected_statuses: vec![200],
                json_assertions: vec![JsonAssertion {
                    path: "code".into(),
                    op: JsonAssertOp::In(vec!["0".into(), "200".into()]),
                }],
                ..Default::default()
            }),
        ),
    ]
}

/// 构造拆分为 2 段的 WGT 流程步骤：`(构建打包校验 1..=5, 鉴权上传通知发布 6..=9)`。
/// 发布段自动引用 `build_job_id` 导出的具名产物与版本号。
pub fn build_wgt_split_steps(
    build_job_id: &str,
    target_key: &str,
    target_label: &str,
    api_conn_id: Option<&str>,
) -> (Vec<StepSpec>, Vec<StepSpec>) {
    let all = build_wgt_9_steps(target_key, target_label, api_conn_id);
    let (build_steps, mut publish_steps): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|s| s.kind.effective_phase(s.phase) != StepPhase::Deploy);
    let ver_name_ref = format!("jobs.{build_job_id}.outputs.version_name");
    let ver_code_ref = format!("jobs.{build_job_id}.outputs.version_code");
    let art_ref = format!("jobs.{build_job_id}.artifacts.wgt.");
    for st in &mut publish_steps {
        if let StepKind::HttpRequest(ref mut req) = st.kind {
            if let Some(ref mut body) = req.body_json {
                *body = body
                    .replace("steps.verify.artifacts.wgt.", &art_ref)
                    .replace("version.name", &ver_name_ref)
                    .replace("version.code", &ver_code_ref);
            }
            for mf in &mut req.multipart_files {
                mf.path = mf.path.replace("steps.verify.artifacts.wgt.", &art_ref);
            }
        }
    }
    (build_steps, publish_steps)
}

/// 通过探测工作区仓库清单初始化 v2 配置（复用原有 v1 探测并自动转换为 DAG）。
pub fn seed_v2_config(
    workspace_root: &Path,
    repos: &[(String, PathBuf)],
    policy: Option<&gitspace_domain::policy::Policy>,
) -> CicdWorkspaceConfigV2 {
    let v1 = super::super::discovery::seed_cicd_targets(workspace_root, repos, policy);
    super::migrate::migrate_v1_to_v2(&v1)
}

/// 将已保存的 v2 配置与最新仓库清单对账（保留用户已编排的节点、坐标与边，仅为新增仓库补充默认节点）。
pub fn reconcile_v2_config(
    mut existing: CicdWorkspaceConfigV2,
    workspace_root: &Path,
    repos: &[(String, PathBuf)],
    policy: Option<&gitspace_domain::policy::Policy>,
) -> CicdWorkspaceConfigV2 {
    if existing.environments.is_empty() {
        existing.environments = default_environments_v2();
    }
    if existing.pipelines.is_empty() {
        existing.pipelines.push(PipelineSpec {
            id: "main".into(),
            name: "默认发布流水线".into(),
            description: None,
            fail_fast: existing.runner.fail_fast,
            inputs: Vec::new(),
            lanes: Vec::new(),
            stages: default_matrix_stages(),
            jobs: Vec::new(),
        });
        existing.active_pipeline_id = Some("main".into());
    }
    let seeded = seed_v2_config(workspace_root, repos, policy);
    let existing_repos: BTreeSet<String> = existing
        .pipelines
        .iter()
        .flat_map(|p| p.jobs.iter())
        .filter_map(|j| j.repo_binding.as_ref().map(|b| b.repo_rel.clone()))
        .collect();
    let existing_ids: BTreeSet<String> = existing
        .pipelines
        .iter()
        .flat_map(|p| p.jobs.iter().map(|j| j.id.clone()))
        .collect();
    let existing_groups: BTreeSet<String> = existing
        .pipelines
        .iter()
        .flat_map(|p| {
            p.jobs.iter().flat_map(|j| {
                j.group_key
                    .clone()
                    .into_iter()
                    .chain(std::iter::once(j.id.clone()))
            })
        })
        .collect();

    if let Some(active) = existing.active_pipeline_mut()
        && let Some(seed_pipe) = seeded.pipelines.first()
    {
        let had_existing_jobs = !active.jobs.is_empty();
        let mut next_y = active
            .jobs
            .iter()
            .enumerate()
            .map(|(i, j)| j.ui_pos.map_or(44.0 + (i / 3) as f32 * 124.0, |p| p.y))
            .fold(44.0f32, f32::max)
            + 124.0;
        let mut added = false;
        for sjob in &seed_pipe.jobs {
            let repo_rel = sjob.repo_binding.as_ref().map(|b| b.repo_rel.as_str());
            let already_has_repo = repo_rel.is_some_and(|r| existing_repos.contains(r));
            let already_has_group = sjob
                .group_key
                .as_deref()
                .is_some_and(|g| existing_groups.contains(g));
            if !already_has_repo && !already_has_group && !existing_ids.contains(&sjob.id) {
                let mut new_job = sjob.clone();
                if active.stages.is_empty() {
                    new_job.stage_id = None;
                }
                if had_existing_jobs {
                    new_job.ui_pos = Some(CanvasPos { x: 48.0, y: next_y });
                    next_y += 124.0;
                }
                active.jobs.push(new_job);
                added = true;
            }
        }
        if added && !had_existing_jobs && active.jobs.iter().any(|j| j.ui_pos.is_none()) {
            auto_layout_pipeline_with_stages(&active.stages, &mut active.jobs);
        }
    }
    existing
}

/// 复用 `bash_parser` 从 `deploy/` 目录无损提取非敏感 SSH 连接与脚本信息并按默认 ID 合并至 v2 配置。
/// 不会经有损 `project_v2_to_v1` 往返，也不会覆盖用户自定义的额外 SSH/HTTP/Webhook 连接档案。
pub fn extract_v2_from_deploy_dir(
    workspace_root: &Path,
    cfg: &mut CicdWorkspaceConfigV2,
    current_branches: &BTreeMap<String, String>,
) -> bash_parser::ConfigExtractSummary {
    let mut seed_targets = Vec::new();
    let mut seen_target_keys = BTreeSet::new();
    for p in &cfg.pipelines {
        for j in &p.jobs {
            if let Some(ref rb) = j.repo_binding {
                let key = j.group_key.clone().unwrap_or_else(|| j.id.clone());
                if seen_target_keys.insert(key.clone()) {
                    seed_targets.push(crate::cicd::CicdTargetConfig {
                        id: key.clone(),
                        label: j.name.clone(),
                        repo_rel: rb.repo_rel.clone(),
                        dev_branch: rb.dev_branch.clone(),
                        remote_name: rb.remote_name.clone(),
                        reusable_deploy_dir: rb.reusable_deploy_dir.clone(),
                        deploy_target_key: j
                            .steps
                            .iter()
                            .find_map(|st| match &st.kind {
                                StepKind::SshExec(sx) if !sx.target_key.trim().is_empty() => {
                                    Some(sx.target_key.clone())
                                }
                                _ => None,
                            })
                            .unwrap_or(key),
                        ..Default::default()
                    });
                }
            }
        }
    }
    let mut tmp_v1 = CicdWorkspaceConfig {
        log_dir: cfg.runner.log_dir.clone(),
        artifact_dir: cfg.runner.artifact_dir.clone(),
        deploy_repos_root: cfg.runner.deploy_repos_root.clone(),
        external_bash_scripts: cfg.external_bash_scripts.clone(),
        environments: cfg
            .environments
            .iter()
            .map(|e| crate::cicd::DeployEnv {
                id: e.id.clone(),
                name: e.name.clone(),
                production: e.production,
                config_path: e.credentials_file.clone(),
                require_0600: e.require_0600,
                ..Default::default()
            })
            .collect(),
        targets: seed_targets,
        ..Default::default()
    };
    let summary = bash_parser::extract_cicd_config_from_deploy_dir(
        workspace_root,
        &mut tmp_v1,
        current_branches,
    );
    if cfg.runner.log_dir.is_none() {
        cfg.runner.log_dir = tmp_v1.log_dir;
    }
    if cfg.runner.artifact_dir.is_none() {
        cfg.runner.artifact_dir = tmp_v1.artifact_dir;
    }
    if cfg.runner.deploy_repos_root.is_none() {
        cfg.runner.deploy_repos_root = tmp_v1.deploy_repos_root;
    }
    // 仅更新 `ssh-default` / `script-default` 档案或缺失时追加，绝不覆盖用户自定义额外连接档案。
    for env_v1 in &tmp_v1.environments {
        if let Some(env_v2) = cfg.environments.iter_mut().find(|e| e.id == env_v1.id) {
            if env_v2.credentials_file.is_none() && env_v1.config_path.is_some() {
                env_v2.credentials_file = env_v1.config_path.clone();
            }
            if let Some(ref srv) = env_v1.server {
                let ssh_spec = Box::new(super::migrate::ssh_v1_to_v2(srv));
                if let Some(conn) = env_v2
                    .connections
                    .iter_mut()
                    .find(|c| c.id == "ssh-default")
                {
                    if matches!(conn.kind, ConnectionKind::SshHost(_)) {
                        conn.kind = ConnectionKind::SshHost(ssh_spec);
                    }
                } else {
                    env_v2.connections.push(ConnectionProfile {
                        id: "ssh-default".into(),
                        name: "默认 SSH 主机".into(),
                        kind: ConnectionKind::SshHost(ssh_spec),
                    });
                }
            }
            if let Some(ref script) = env_v1.deploy_script
                && !script.trim().is_empty()
            {
                let ls = LocalScriptConnectionSpec {
                    script_path: script.clone(),
                    default_args: env_v1.deploy_args.clone(),
                };
                if let Some(conn) = env_v2
                    .connections
                    .iter_mut()
                    .find(|c| c.id == "script-default")
                {
                    if matches!(conn.kind, ConnectionKind::LocalScript(_)) {
                        conn.kind = ConnectionKind::LocalScript(ls);
                    }
                } else {
                    env_v2.connections.push(ConnectionProfile {
                        id: "script-default".into(),
                        name: "本地发布脚本".into(),
                        kind: ConnectionKind::LocalScript(ls),
                    });
                }
            }
        }
    }
    // 仅补齐当前为空的开发分支、独立部署目录与部署键。
    for t in &tmp_v1.targets {
        for p in &mut cfg.pipelines {
            for j in &mut p.jobs {
                let matched = j.id == t.id
                    || j.group_key.as_deref() == Some(t.id.as_str())
                    || j.id == format!("{}-build", t.id)
                    || j.id == format!("{}-upload", t.id)
                    || j.id == format!("{}-deploy", t.id);
                if matched {
                    if let Some(ref mut rb) = j.repo_binding {
                        if rb.dev_branch.is_none() && t.dev_branch.is_some() {
                            rb.dev_branch = t.dev_branch.clone();
                        }
                        if rb.reusable_deploy_dir.is_none() && t.reusable_deploy_dir.is_some() {
                            rb.reusable_deploy_dir = t.reusable_deploy_dir.clone();
                        }
                    }
                    for st in &mut j.steps {
                        if let StepKind::SshExec(ref mut sx) = st.kind
                            && !t.deploy_target_key.trim().is_empty()
                        {
                            if sx.target_key.trim().is_empty() {
                                sx.target_key = t.deploy_target_key.clone();
                            }
                            if sx.remote_dest_path.is_none() {
                                sx.remote_dest_path = t.remote_dest_path.clone();
                            }
                            if sx.remote_script_override.is_none() {
                                sx.remote_script_override = t.remote_script_override.clone();
                            }
                            if sx.remote_script_args.is_empty() {
                                sx.remote_script_args = t.remote_script_args_override.clone();
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = DeployStage::Auto;
    summary
}
