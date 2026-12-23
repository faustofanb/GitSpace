//! 通用本地 CI/CD 与原生服务器 CD 引擎。支持按仓库独立配置构建与产物、选取主检出/任务工作树、
//! 任意本地分支、开发分支最新提交或挑提交新建发布分支，支持真并发构建池、
//! 纯 Rust 内容指纹缓存、产物打包与权限规范化、日志/产物轮转、外部 `0600` `.conf` 同步、
//! SSH/SCP/sudo 并发上传与双闸门串行远端部署，以及从日志反推线上版本对比。
//! 不执行破坏主仓工作区的 `git reset`/`git clean`，不将明文密码写入持久化配置或日志。

mod archive;
pub mod bash_parser;
mod cache;
pub mod cd;
pub mod conf;
mod config;
mod discovery;
pub mod logs;
pub mod pipeline;
mod process;
mod runner;
pub mod toolchain;
pub mod v2;

#[cfg(test)]
mod tests;

pub use bash_parser::{
    BashScriptConfigSuggestion, BashScriptFlag, BashScriptRole, BashScriptRunResult,
    BashScriptTemplate, ConfigExtractSummary, ParsedBashScript, RepoLockEntry,
    create_bash_script_from_template, discover_bash_deploy_scripts, execute_external_bash_script,
    execute_external_bash_script_with_toolchain, extract_cicd_config_from_deploy_dir,
    parse_bash_deploy_script, parse_repos_lock_file, read_bash_script_content,
    save_bash_script_content, suggest_config_from_bash_script,
};
pub use cd::{
    CdToolOverrides, RemoteOpKind, RemoteStagingGuard, UploadItem, deploy_remote_target,
    deploy_remote_target_with_tail, describe_remote_failure, execute_remote_op,
    preflight_remote_server, resolve_remote_dest_path, shell_quote, upload_artifacts_parallel,
    wait_for_http_health,
};
pub use conf::{
    EnvServerCredentials, EnvServerPreview, RemoteOpsTemplates, SecretScrubber, ServerSshConfig,
    SshAuthMode, check_conf_0600, fix_conf_0600, load_env_from_conf, normalize_conf_prefix,
    read_conf_tool_bins, read_external_conf, resolve_env_server_preview, sync_env_to_conf,
    upsert_conf_entries, validate_posix_remote_path, validate_server_ssh_config,
};
pub use config::{
    CicdEvent, CicdResources, CicdRunContext, CicdRunMode, CicdRunRecord, CicdSource,
    CicdTargetConfig, CicdTargetRequest, CicdWorkspaceConfig, DeployEnv, DirtyBranchPolicy,
    ReleaseCheckoutStrategy, TargetRunRecord, TargetStage, default_environments,
};
pub use discovery::{reconcile_cicd_targets, seed_cicd_targets};
pub use logs::{
    DeployedVersionInfo, compare_target_with_deployed, infer_latest_deployed_version,
    read_log_tail_lines,
};
pub use pipeline::{
    DeployStage, ExecutionWave, PipelinePlan, effective_deploy_stage, format_plan_waves_summary,
    generate_mise_pipeline_toml, resolve_build_plan, resolve_deploy_plan,
};
pub use process::format_bytes;
pub(crate) use process::{
    CombinedCancelGuard, DirLockGuard, PreparedTarget, TempWorktreeGuard, check_config_0600,
    cleanup_prepared, configure_child_process_group, ensure_safe_reusable_dir, expand_deploy_args,
    is_aborted, now_stamp, terminate_child_process_group,
};
pub use runner::{execute_cicd_run, execute_cicd_run_with_context};
pub use toolchain::{
    CicdToolchainConfig, DetectedTool, MiseTaskInfo, MiseTasksSnapshot, ToolchainStatus,
    build_effective_toolchain_env, build_effective_toolchain_env_for_dir, detect_toolchains,
    discover_mise_tasks, execute_mise_task, install_tool_with_mise, resolve_executable_in_path,
    resolve_shell_env_var, validate_mise_task_name,
};

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicU64;

pub(crate) static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// 检查当前工作区是否“仅包含未暂存、已跟踪且命中 `git.generated_files` 的变动”。
/// 若存在任意非生成文件、已暂存或未跟踪文件则返回 `None`（沿用原脏检查策略）。
pub(crate) fn generated_only_dirty_paths(dir: &Path, patterns: &[String]) -> Option<Vec<String>> {
    if patterns.is_empty() {
        return None;
    }
    let entries = gitspace_git::cicd::list_dirty_entries(dir).ok()?;
    if entries.is_empty() {
        return Some(Vec::new());
    }
    let mut matched = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.staged
            || entry.untracked
            || !entry.unstaged
            || !gitspace_domain::policy::matches_generated_file(&entry.path, patterns)
        {
            return None;
        }
        matched.push(entry.path);
    }
    Some(matched)
}

/// 记录构建/命令开始前已处于脏状态的生成文件路径集合（避免事后误还原用户预先改动）。
pub fn snapshot_dirty_generated_paths(dir: &Path, patterns: &[String]) -> BTreeSet<String> {
    if patterns.is_empty() {
        return BTreeSet::new();
    }
    gitspace_git::cicd::list_dirty_entries(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| gitspace_domain::policy::matches_generated_file(&e.path, patterns))
        .map(|e| e.path)
        .collect()
}

/// 构建/命令结束后，仅还原「执行前干净、执行后变为未暂存已跟踪改动且命中规则」的生成文件。
pub fn restore_newly_dirty_generated_paths(
    dir: &Path,
    patterns: &[String],
    pre_dirty: &BTreeSet<String>,
) -> Vec<String> {
    if patterns.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = gitspace_git::cicd::list_dirty_entries(dir) else {
        return Vec::new();
    };
    let to_restore: Vec<String> = entries
        .into_iter()
        .filter(|e| {
            !e.staged
                && !e.untracked
                && e.unstaged
                && !pre_dirty.contains(&e.path)
                && gitspace_domain::policy::matches_generated_file(&e.path, patterns)
        })
        .map(|e| e.path)
        .collect();
    if to_restore.is_empty() {
        return Vec::new();
    }
    if gitspace_git::cicd::restore_tracked_paths(dir, &to_restore).is_ok() {
        to_restore
    } else {
        Vec::new()
    }
}
