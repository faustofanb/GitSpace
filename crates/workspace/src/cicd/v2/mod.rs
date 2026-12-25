//! 通用 CI/CD v2 执行引擎、模板库、v1→v2 无损迁移与事件驱动 DAG 调度器。

pub mod md5;

/// 绑定实际连接、输入和完整流水线，历史记录仅保存摘要。
pub fn execution_fingerprint(
    pipe: &gitspace_domain::cicd::PipelineSpec,
    env: &gitspace_domain::cicd::EnvironmentProfile,
    inputs: &BTreeMap<String, String>,
) -> String {
    let mut h = gitspace_application::Sha256Hasher::new();
    if let Ok(raw) = serde_json::to_vec(&(pipe, env, inputs)) {
        h.update(&raw);
    }
    h.finalize_hex()
}

/// 历史制品必须是原始单文件，拒绝符号链接、摘要缺失与同路径替换。
pub fn verify_history_artifact(a: &gitspace_domain::cicd::ArtifactRecord) -> std::io::Result<()> {
    let path = std::path::Path::new(&a.path);
    if !path.is_absolute()
        || !path.symlink_metadata()?.is_file()
        || path.metadata()?.len() != a.bytes
        || a.sha256.as_deref() != Some(super::archive::file_sha256(path)?.as_str())
    {
        return Err(std::io::Error::other(format!(
            "制品 {} 缺少可信摘要或文件已变化，禁止复用",
            a.name
        )));
    }
    Ok(())
}
/// 对历史版本与当前已选检出做只读比较。无法验证隔离分支时不假定版本仍然有效。
pub fn check_local_versions(
    pipe: &gitspace_domain::cicd::PipelineSpec,
    prior: &RunRecordV2,
    sources: &BTreeMap<String, JobSourceBinding>,
) -> Vec<String> {
    use gitspace_domain::cicd::StepKind;
    let mut blocked = Vec::new();
    for job in prior.successful_jobs() {
        let Some(spec) = pipe.jobs.iter().find(|s| s.id == job.id) else {
            continue;
        };
        for step in &spec.steps {
            let StepKind::VersionBump(version) = &step.kind else {
                continue;
            };
            let Some(CicdSource::CurrentCheckout { path, .. }) =
                sources.get(&job.id).map(|b| &b.source)
            else {
                blocked.push(format!("{} 缺少可核验的版本文件检出", job.id));
                continue;
            };
            match steps::version_bump::read_version_readonly(path, version) {
                Ok((name, code)) => {
                    let old = job.outputs_public.get("version_name");
                    let number = job.outputs_public.get("version_code");
                    if old != Some(&name) || number != Some(&code) {
                        let public = |s: &str| {
                            if s.len() <= 64
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b))
                            {
                                s.to_owned()
                            } else {
                                "未知".into()
                            }
                        };
                        blocked.push(format!(
                            "{} 版本变化 · {} → {}，可能已生成新版，未核实是否发布",
                            job.id,
                            public(old.map_or("", String::as_str)),
                            public(&name)
                        ));
                    }
                }
                Err(_) => blocked.push(format!("{} 当前版本读取失败，不能核实历史制品", job.id)),
            }
        }
    }
    blocked
}

pub mod migrate;
pub mod scheduler;
pub mod settings;
pub mod steps;
pub mod templates;

#[cfg(test)]
mod tests;

use super::{CdToolOverrides, CicdSource};
use gitspace_domain::cicd::{CicdRunEventV2, RunRecordV2};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// 单个 DAG 节点在运行时绑定的源码来源与仓库根路径。
#[derive(Clone, Debug)]
pub struct JobSourceBinding {
    /// 对应仓库主检出根目录绝对路径。
    pub repo_root: PathBuf,
    /// 本次运行选取的源码来源。
    pub source: CicdSource,
}

/// 一次 v2 流水线运行的上下文路径、资源与安全保护边界。
#[derive(Clone, Debug)]
pub struct CicdRunContextV2 {
    /// 并发互斥锁目录。
    pub lock_path: PathBuf,
    /// 临时隔离工作树根目录。
    pub tmp_root: PathBuf,
    /// 日志根目录。
    pub log_root: PathBuf,
    /// 产物根目录。
    pub artifact_root: PathBuf,
    /// 构建缓存根目录。
    pub cache_root: PathBuf,
    /// 保留最近日志份数。
    pub keep_logs: usize,
    /// 保留最近产物份数。
    pub keep_runs: usize,
    /// 是否处于人工验收保护期（拦截真实发布与自动推送）。
    pub manual_protected: bool,
    /// 是否已显式批准本次高风险审批闸门（如正式环境确认）。
    pub approval_granted: bool,
    /// 是否授权流水线步骤执行 `git commit && git push`。
    pub allow_ci_git_push: bool,
    /// CD 底层工具覆写（测试注入离线桩）。
    pub cd_tools: CdToolOverrides,
    /// 运行时输入参数值。
    pub inputs: BTreeMap<String, String>,
    /// 若为断点续跑或子集运行，仅执行此集合内节点（`None` 表示运行全部启用节点）。
    pub only_job_ids: Option<BTreeSet<String>>,
    /// 断点续跑时传入的上次运行记录（用于复用已通过节点的制品与输出）。
    pub prior_run: Option<RunRecordV2>,
    /// 仅桌面经人工核对提交的外部核验编号，未提供时结果未知不得继续。
    pub review_reference: Option<String>,
    /// 额外全局资源预算与工具链配置。
    pub runner: gitspace_domain::cicd::RunnerConfig,
    /// 按仓库相对路径映射的 `git.generated_files` 规则，用于构建前豁免与构建后洁净差集还原。
    pub generated_files_by_repo: BTreeMap<String, Vec<String>>,
    /// 其他已配置环境的 `.conf` 前缀列表，用于在读取共享 `.conf` 时隔离跨环境凭据。
    pub other_env_prefixes: Vec<String>,
}

pub use migrate::{migrate_v1_to_v2, project_run_v1_to_v2, project_run_v2_to_v1, project_v2_to_v1};
pub use scheduler::execute_pipeline_run;
pub use templates::{
    JobTemplateKind, build_job_from_template, build_wgt_split_steps, extract_v2_from_deploy_dir,
    reconcile_v2_config, seed_v2_config,
};

/// 便于调用方直接引用领域事件与运行记录类型。
pub type V2Event = CicdRunEventV2;
