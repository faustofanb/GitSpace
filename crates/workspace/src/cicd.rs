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
pub mod logs;
pub mod pipeline;
pub mod toolchain;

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
    validate_posix_remote_path, validate_server_ssh_config,
};
pub use logs::{
    DeployedVersionInfo, compare_target_with_deployed, infer_latest_deployed_version,
    read_log_tail_lines,
};
pub use pipeline::{
    DeployStage, ExecutionWave, PipelinePlan, effective_deploy_stage, format_plan_waves_summary,
    generate_mise_pipeline_toml, resolve_build_plan, resolve_deploy_plan,
};
pub use toolchain::{
    CicdToolchainConfig, DetectedTool, MiseTaskInfo, MiseTasksSnapshot, ToolchainStatus,
    build_effective_toolchain_env, build_effective_toolchain_env_for_dir, detect_toolchains,
    discover_mise_tasks, execute_mise_task, install_tool_with_mise, resolve_executable_in_path,
    resolve_shell_env_var, validate_mise_task_name,
};

use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use archive::{resolve_artifact, verify_and_prepare_artifact};
use cache::{compute_build_cache_key, restore_cached_artifact, store_cached_artifact};
use gitspace_domain::{WorkspaceKey, discovery::Override, policy::Policy};
use gitspace_git::cicd::{
    ReleaseBranchOutcome, ReleaseCheckoutMode, add_detached_worktree_at_oid,
    assemble_selective_release_branch, delete_local_branch, detach_head,
    inspect_primary_pull_target, list_recent_commits, resolve_commit_oid, sync_reusable_deploy_dir,
};
use logs::{DeployMetaLine, RunLogWriter, prune_old_entries};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// 部署环境定义（不含任何凭据，仅引用外部配置文件路径）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployEnv {
    /// 稳定标识（如 `test`、`prod`）。
    pub id: String,
    /// 中文显示名称。
    pub name: String,
    /// 是否为正式环境（执行发布前强制高风险提示与二次确认）。
    #[serde(default)]
    pub production: bool,
    /// 外部受控配置文件路径（可选，不读取其内容）。
    #[serde(default)]
    pub config_path: Option<String>,
    /// 是否要求外部配置文件权限为 `0600`。
    #[serde(default)]
    pub require_0600: bool,
    /// 默认本地发布脚本路径（可选）。
    #[serde(default)]
    pub deploy_script: Option<String>,
    /// 默认发布参数模板，支持 `{env}`、`{target}`、`{artifact}`、`{extra_artifact}`、`{worktree}`、`{branch}`、`{commit}`、`{dry_run_flag}`。
    #[serde(default)]
    pub deploy_args: Vec<String>,
    /// 可选原生服务器 SSH / CD 配置（不含密码；凭据从 `config_path` 外部 `0600` 文件读取）。
    #[serde(default)]
    pub server: Option<ServerSshConfig>,
}

/// 本地构建并发与内存预算。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdResources {
    /// 并行目标数上限（建议默认 1，适配受限内存环境）。
    #[serde(default = "default_one")]
    pub build_jobs: usize,
    /// 并行上传目标数上限（1–6，默认 2）。
    #[serde(default = "default_two")]
    pub upload_jobs: usize,
    /// 前端/工具内部工作线程数。
    #[serde(default = "default_two")]
    pub build_workers: usize,
    /// Node 堆上限（MiB）。
    #[serde(default = "default_node_heap")]
    pub node_heap_mb: usize,
    /// JVM 堆上限（MiB）。
    #[serde(default = "default_jvm_heap")]
    pub jvm_heap_mb: usize,
    /// macOS 下使用低优先级 `nice -n 10` 运行构建，避免卡顿桌面。
    #[serde(default = "default_true")]
    pub background_nice: bool,
    /// 提示工具复用本地构建缓存。
    #[serde(default = "default_true")]
    pub use_cache: bool,
}

fn default_one() -> usize {
    1
}
fn default_two() -> usize {
    2
}
fn default_five() -> usize {
    5
}
fn default_thirty() -> usize {
    30
}
fn default_node_heap() -> usize {
    4096
}
fn default_jvm_heap() -> usize {
    2048
}
fn default_true() -> bool {
    true
}
fn default_schema_version() -> u32 {
    1
}
fn default_origin() -> String {
    "origin".into()
}

impl Default for CicdResources {
    /// 返回适配受限内存环境的安全默认资源预算。
    fn default() -> Self {
        Self {
            build_jobs: 1,
            upload_jobs: 2,
            build_workers: 2,
            node_heap_mb: 4096,
            jvm_heap_mb: 2048,
            background_nice: true,
            use_cache: true,
        }
    }
}

/// 发布源检出策略（优先支持复用独立部署目录，避免工作树占用磁盘空间）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseCheckoutStrategy {
    /// 复用独立未纳管的部署克隆目录（保留 `.gitignore` 中的依赖与编译缓存）。
    ReusableDeployDir {
        /// 独立部署目录绝对路径（禁止指向主开发仓本身进行清理重置）。
        path: PathBuf,
        /// 是否允许在同步前执行 `git reset --hard` 与 `git clean -fd`（绝不使用 `-x`）。
        allow_clean_reset: bool,
    },
    /// 按需在应用临时目录下创建隔离工作树。
    IsolatedWorktree {
        /// 运行结束后是否保留该工作树（默认 `false` 自动清理）。
        keep_worktree: bool,
    },
    /// 直接在当前仓库原地新建并检出分支（强制要求工作区干净）。
    InPlaceCheckout,
}

impl ReleaseCheckoutStrategy {
    /// 返回简洁中文策略标签。
    pub fn label(&self) -> &'static str {
        match self {
            Self::ReusableDeployDir { .. } => "复用部署目录",
            Self::IsolatedWorktree { .. } => "隔离工作树",
            Self::InPlaceCheckout => "原地检出",
        }
    }
}

/// 单个仓库本次打包部署的源码来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CicdSource {
    /// 直接使用用户当前已检出的主目录或任务工作树。
    CurrentCheckout {
        /// 检出绝对路径。
        path: PathBuf,
        /// 界面展示标签。
        label: String,
    },
    /// 选取任意本地分支，在应用临时游离工作树中隔离打包，绝不切换用户当前检出。
    LocalBranch {
        /// 本地分支短名（`refs/heads/<branch>`）。
        branch: String,
    },
    /// 模式 1：选取开发分支最新提交（可选先 fetch 远端），按选定检出策略准备构建目录。
    DevBranchLatest {
        /// 远端名称（如 `origin`）。
        remote: String,
        /// 开发分支短名。
        branch: String,
        /// 构建前是否先拉取远端最新提交。
        fetch_remote: bool,
        /// 检出目录策略。
        checkout_strategy: ReleaseCheckoutStrategy,
    },
    /// 模式 2：基于开发分支剔除不需要部署的提交，新建命名发布分支。
    SelectiveReleaseBranch {
        /// 远端名称（如 `origin`）。
        remote: String,
        /// 基准开发分支短名。
        dev_branch: String,
        /// 构建前是否先拉取远端最新提交。
        fetch_remote: bool,
        /// 新建发布分支短名。
        new_branch: String,
        /// 明确剔除不参与本次部署的提交 OID 列表。
        dropped_oids: Vec<String>,
        /// 构建/发布结束后是否保留该本地发布分支。
        keep_branch: bool,
        /// 检出目录策略。
        checkout_strategy: ReleaseCheckoutStrategy,
    },
}

impl CicdSource {
    /// 简短中文标签。
    pub fn label(&self) -> String {
        match self {
            Self::CurrentCheckout { label, .. } => label.clone(),
            Self::LocalBranch { branch } => format!("本地分支 · {branch}（隔离打包）"),
            Self::DevBranchLatest {
                remote,
                branch,
                fetch_remote,
                checkout_strategy,
            } => {
                if *fetch_remote {
                    format!(
                        "开发最新 · {remote}/{branch}（{}）",
                        checkout_strategy.label()
                    )
                } else {
                    format!("开发本地 · {branch}（{}）", checkout_strategy.label())
                }
            }
            Self::SelectiveReleaseBranch {
                dev_branch,
                new_branch,
                dropped_oids,
                checkout_strategy,
                ..
            } => format!(
                "挑提交 · {new_branch}（基于 {dev_branch}，剔除 {} 笔，{}）",
                dropped_oids.len(),
                checkout_strategy.label()
            ),
        }
    }
}

/// 构建分支存在未提交变更时的处理策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirtyBranchPolicy {
    /// 直接构建失败并提示（默认安全策略）。
    #[default]
    Fail,
    /// 自动丢弃未提交变更（`git reset --hard` + `git clean -fd`，保留 `.gitignore` 依赖缓存）后继续。
    DiscardAndContinue,
    /// 保留当前磁盘变更直接构建（仅在未开启构建前拉取时允许）。
    KeepAndBuild,
}

impl DirtyBranchPolicy {
    /// 中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Fail => "直接失败",
            Self::DiscardAndContinue => "丢弃并继续",
            Self::KeepAndBuild => "保留按磁盘构建",
        }
    }

    /// 中文策略说明。
    pub fn description(self) -> &'static str {
        match self {
            Self::Fail => "检测到未提交变更时立即报错停止，保护本地代码不被覆盖或误打包。",
            Self::DiscardAndContinue => {
                "自动执行 git reset --hard 与 git clean -fd（保留 .gitignore 中的依赖缓存与 .env）后继续构建。"
            }
            Self::KeepAndBuild => {
                "保留本地未提交修改直接按磁盘内容打包（开启「构建前拉取」时仍会安全拦截）。"
            }
        }
    }
}

/// 单个已登记仓库的 CI/CD 目标配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdTargetConfig {
    /// 目标标识。
    pub id: String,
    /// 中文显示名称。
    pub label: String,
    /// 对应工作区内已登记仓库的相对路径。
    pub repo_rel: String,
    /// 是否默认勾选参与构建部署。
    #[serde(default)]
    pub enabled: bool,
    /// 主构建命令（结构化 argv，不经 shell 拼接）。
    #[serde(default)]
    pub build_cmd: Vec<String>,
    /// 主产物相对路径（支持末段 `*` 通配，如 `target/*.jar`）。
    #[serde(default)]
    pub artifact_path: String,
    /// 是否校验归档文件魔数与目录非空。
    #[serde(default = "default_true")]
    pub verify_archive: bool,
    /// 可选附属产物名称（如移动端的更新包）。
    #[serde(default)]
    pub extra_label: Option<String>,
    /// 是否启用附属产物。
    #[serde(default)]
    pub extra_enabled: bool,
    /// 启用附属产物时是否强制要求主产物一并构建发布。
    #[serde(default = "default_true")]
    pub extra_requires_primary: bool,
    /// 附属产物构建命令（结构化 argv）。
    #[serde(default)]
    pub extra_build_cmd: Vec<String>,
    /// 附属产物相对路径。
    #[serde(default)]
    pub extra_artifact_path: String,
    /// 传给发布脚本 `{target}` 的模块标识。
    #[serde(default)]
    pub deploy_target_key: String,
    /// 可选单仓发布命令模板覆写；留空继承环境默认脚本与参数。
    #[serde(default)]
    pub deploy_cmd_override: Vec<String>,
    /// 默认开发分支短名（供模式 1/2 与线上对比使用）。
    #[serde(default)]
    pub dev_branch: Option<String>,
    /// 远端名称（默认 `origin`）。
    #[serde(default = "default_origin")]
    pub remote_name: String,
    /// 可选独立未纳管部署克隆目录路径（复用该目录构建以节省磁盘空间）。
    #[serde(default)]
    pub reusable_deploy_dir: Option<String>,
    /// 当主产物为目录时是否自动修复权限并打包为 ZIP。
    #[serde(default)]
    pub package_as_zip: bool,
    /// 可选必需入口文件名（如 `index.html`）。
    #[serde(default)]
    pub verify_required_entry: Option<String>,
    /// 可选入口文件必须包含的特征文本（如应用资源前缀）。
    #[serde(default)]
    pub verify_entry_pattern: Option<String>,
    /// 是否禁止产物目录中包含符号链接。
    #[serde(default)]
    pub forbid_symlinks: bool,
    /// 是否为该目标启用纯 Rust 内容指纹构建缓存。
    #[serde(default)]
    pub use_build_cache: bool,
    /// 可选单仓构建线程数覆写。
    #[serde(default)]
    pub workers_override: Option<usize>,
    /// 可选单仓 Node 堆上限覆写（MiB）。
    #[serde(default)]
    pub node_heap_override_mb: Option<usize>,
    /// 可选单仓 macOS 后台 I/O 调度开关覆写（`taskpolicy -b`）。
    #[serde(default)]
    pub background_io_override: Option<bool>,
    /// 可选目标产物在服务器上的最终原子落盘绝对路径。
    #[serde(default)]
    pub remote_dest_path: Option<String>,
    /// 可选单仓远端部署脚本绝对路径覆写。
    #[serde(default)]
    pub remote_script_override: Option<String>,
    /// 可选单仓远端部署脚本参数模板覆写。
    #[serde(default)]
    pub remote_script_args_override: Vec<String>,
    /// 可选单仓部署后 HTTP 健康检查 URL（覆写环境默认）。
    #[serde(default)]
    pub post_deploy_health_url: Option<String>,
    /// 单仓覆写：以主检出分支构建前是否先拉取最新远程代码（`None` 继承工作区默认）。
    #[serde(default)]
    pub pull_before_primary_build: Option<bool>,
    /// 可选前置构建命令（结构化 argv；留空时对 pnpm Monorepo 单包过滤构建自动探测 `build:deps`）。
    #[serde(default)]
    pub pre_build_cmd: Vec<String>,
    /// 单仓覆写：构建分支存在未提交变更时的处理策略（`None` 继承工作区默认）。
    #[serde(default)]
    pub dirty_branch_policy: Option<DirtyBranchPolicy>,
    /// 发布阶段角色（`Auto` 时按产物与命令自动推断基础设施/后端/前端/后置）。
    #[serde(default)]
    pub deploy_stage: DeployStage,
    /// 同阶段内发布与构建优先顺序（数值越小越优先，默认 `0`）。
    #[serde(default)]
    pub deploy_order: i32,
    /// 显式发布前置依赖的目标 ID 列表（全部完成并通过健康检查后才部署本目标）。
    #[serde(default)]
    pub deploy_depends_on: Vec<String>,
    /// 显式构建前置依赖的目标 ID 列表（全部构建完成后才启动本目标构建）。
    #[serde(default)]
    pub build_depends_on: Vec<String>,
}

impl CicdTargetConfig {
    /// 计算本目标以主检出分支构建前是否应先拉取最新远程代码。
    pub fn should_pull_primary(&self, workspace_default: bool) -> bool {
        self.pull_before_primary_build.unwrap_or(workspace_default)
    }

    /// 计算本目标生效的未提交变更处理策略。
    pub fn effective_dirty_policy(
        &self,
        workspace_default: DirtyBranchPolicy,
    ) -> DirtyBranchPolicy {
        self.dirty_branch_policy.unwrap_or(workspace_default)
    }
}

/// 工作区级本地 CI/CD 配置（`<workspace_uid>/cicd-config.json`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdWorkspaceConfig {
    /// 结构版本。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 部署环境清单。
    #[serde(default)]
    pub environments: Vec<DeployEnv>,
    /// 各仓库目标配置。
    #[serde(default)]
    pub targets: Vec<CicdTargetConfig>,
    /// 本机构建资源预算。
    #[serde(default)]
    pub resources: CicdResources,
    /// 可选自定义构建日志根目录（留空使用工作区私有 `cicd-logs`）。
    #[serde(default)]
    pub log_dir: Option<String>,
    /// 可选自定义构建产物留存根目录（留空使用工作区私有 `cicd-artifacts`）。
    #[serde(default)]
    pub artifact_dir: Option<String>,
    /// 可选独立部署仓库根目录。
    #[serde(default)]
    pub deploy_repos_root: Option<String>,
    /// 自动保留最近构建产物份数。
    #[serde(default = "default_five")]
    pub keep_runs: usize,
    /// 自动保留最近构建日志份数。
    #[serde(default = "default_thirty")]
    pub keep_logs: usize,
    /// 全局默认是否启用构建产物内容指纹缓存。
    #[serde(default)]
    pub cache_enabled: bool,
    /// 用户额外登记的外部独立 Bash CI/CD 脚本或扫描目录路径。
    #[serde(default)]
    pub external_bash_scripts: Vec<String>,
    /// 本机构建工具链环境继承与 `mise` 集成配置。
    #[serde(default)]
    pub toolchain: CicdToolchainConfig,
    /// 以主检出分支构建前是否默认先拉取最新远程代码（默认 `false`）。
    #[serde(default)]
    pub pull_before_primary_build: bool,
    /// 原子整体构建：任一目标失败时自动中止其余在途与排队目标（默认 `true`）。
    #[serde(default = "default_true")]
    pub fail_fast: bool,
    /// 工作区默认脏分支处理策略（默认 `Fail`，检测到未提交变更时直接构建失败）。
    #[serde(default)]
    pub dirty_branch_policy: DirtyBranchPolicy,
    /// 是否默认强制后端服务先于前端应用完成发布与健康检查（默认 `true`）。
    #[serde(default = "default_true")]
    pub enforce_backend_before_frontend: bool,
}

impl Default for CicdWorkspaceConfig {
    /// 返回包含测试/正式双环境的通用默认配置。
    fn default() -> Self {
        Self {
            schema_version: 1,
            environments: default_environments(),
            targets: Vec::new(),
            resources: CicdResources::default(),
            log_dir: None,
            artifact_dir: None,
            deploy_repos_root: None,
            keep_runs: default_five(),
            keep_logs: default_thirty(),
            cache_enabled: false,
            external_bash_scripts: Vec::new(),
            toolchain: CicdToolchainConfig::default(),
            pull_before_primary_build: false,
            fail_fast: true,
            dirty_branch_policy: DirtyBranchPolicy::default(),
            enforce_backend_before_frontend: true,
        }
    }
}

/// 默认通用测试与正式环境。
pub fn default_environments() -> Vec<DeployEnv> {
    vec![
        DeployEnv {
            id: "test".into(),
            name: "测试环境".into(),
            production: false,
            config_path: None,
            require_0600: true,
            deploy_script: None,
            deploy_args: vec![
                "{env}".into(),
                "{target}".into(),
                "{artifact}".into(),
                "{dry_run_flag}".into(),
            ],
            server: None,
        },
        DeployEnv {
            id: "prod".into(),
            name: "正式环境".into(),
            production: true,
            config_path: None,
            require_0600: true,
            deploy_script: None,
            deploy_args: vec![
                "{env}".into(),
                "{target}".into(),
                "{artifact}".into(),
                "{dry_run_flag}".into(),
            ],
            server: None,
        },
    ]
}

/// 流水线运行模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CicdRunMode {
    /// 预演：检查配置、分支/工作树与已有制品，并向发布脚本传递预演参数。
    DryRun,
    /// 仅在本地执行构建与制品校验，不触发发布。
    BuildOnly,
    /// 仅跳过构建直接校验既有/显式产物并执行上传与发布。
    DeployOnly,
    /// 完整流程：预检 → 并发构建 → 制品校验 → 并发上传 → 串行发布。
    BuildAndDeploy,
}

impl CicdRunMode {
    /// 中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::DryRun => "预演",
            Self::BuildOnly => "仅构建",
            Self::DeployOnly => "仅发布",
            Self::BuildAndDeploy => "构建并发布",
        }
    }

    /// 持久化/元数据键名。
    pub fn key(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::BuildOnly => "build_only",
            Self::DeployOnly => "deploy_only",
            Self::BuildAndDeploy => "build_and_deploy",
        }
    }
}

/// 单个目标当前所处阶段。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetStage {
    /// 等待开始执行。
    #[default]
    Pending,
    /// 预检源码来源、权限与远端状态。
    Preflight,
    /// 执行构建与打包命令。
    Building,
    /// 校验产物存在性、非空与归档头。
    Verifying,
    /// 并发上传制品至服务器暂存目录。
    Uploading,
    /// 制品已上传至远端暂存区，等待按编排顺序串行部署。
    Uploaded,
    /// 执行预演或受控发布。
    Deploying,
    /// 当前目标执行通过。
    Passed,
    /// 当前目标执行失败。
    Failed,
    /// 因闸门、验收保护或缺少脚本而跳过。
    Skipped,
    /// 被用户主动中止。
    Cancelled,
}

impl TargetStage {
    /// 中文阶段标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "待执行",
            Self::Preflight => "预检中",
            Self::Building => "构建中",
            Self::Verifying => "校验中",
            Self::Uploading => "上传中",
            Self::Uploaded => "已上传",
            Self::Deploying => "发布中",
            Self::Passed => "已通过",
            Self::Failed => "失败",
            Self::Skipped => "已跳过",
            Self::Cancelled => "已中止",
        }
    }
}

/// 单个目标的运行结果快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRunRecord {
    /// 目标标识。
    pub id: String,
    /// 仓库相对路径。
    pub repo_rel: String,
    /// 目标名称。
    pub label: String,
    /// 源码来源描述（工作树、本地分支或挑提交发布分支）。
    pub source_label: String,
    /// 实际参与构建的分支名。
    pub branch: String,
    /// 实际 HEAD 完整提交号。
    pub commit_oid: String,
    /// 构建前是否检测到未提交变更。
    pub dirty: bool,
    /// 当前或最终阶段。
    #[serde(default)]
    pub stage: TargetStage,
    /// 解析出的主制品路径。
    #[serde(default)]
    pub artifact_resolved: Option<String>,
    /// 主制品总字节数。
    #[serde(default)]
    pub artifact_bytes: Option<u64>,
    /// 解析出的附属制品路径。
    #[serde(default)]
    pub extra_artifact_resolved: Option<String>,
    /// 耗时（毫秒）。
    #[serde(default)]
    pub elapsed_ms: u64,
    /// 失败或跳过原因。
    #[serde(default)]
    pub error: Option<String>,
    /// 基准开发分支完整提交 OID（模式 1/2 时记录）。
    #[serde(default)]
    pub base_dev_oid: Option<String>,
    /// 新建命名发布分支名（模式 2 时记录）。
    #[serde(default)]
    pub release_branch: Option<String>,
    /// 挑提交重放包含的提交 OID 列表。
    #[serde(default)]
    pub included_commits: Vec<String>,
    /// 本次明确剔除不部署的提交 OID 列表。
    #[serde(default)]
    pub dropped_commits: Vec<String>,
    /// 该目标独立构建日志文件路径。
    #[serde(default)]
    pub build_log_path: Option<String>,
    /// 主制品 SHA256 摘要（单文件产物）。
    #[serde(default)]
    pub artifact_sha256: Option<String>,
    /// 本次构建是否命中了内容指纹缓存。
    #[serde(default)]
    pub cache_hit: bool,
    /// 该目标独立上传日志文件路径。
    #[serde(default)]
    pub upload_log_path: Option<String>,
    /// 该目标独立远端 CD 日志文件路径。
    #[serde(default)]
    pub cd_log_path: Option<String>,
    /// 远端暂存上传路径。
    #[serde(default)]
    pub remote_staged_path: Option<String>,
    /// 远端 CD 脚本或命令退出码。
    #[serde(default)]
    pub cd_exit_code: Option<i32>,
    /// 若最终失败，记录触发失败时所处的具体流水线阶段（兼容旧记录缺省为 `None`）。
    #[serde(default)]
    pub failed_stage: Option<TargetStage>,
}

/// 一次本地 CI/CD 运行的持久化记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdRunRecord {
    /// 运行 ID。
    pub run_id: String,
    /// 启动时间戳文本（UTC 秒级或可读格式）。
    pub started_at: String,
    /// 目标环境 ID。
    pub env_id: String,
    /// 目标环境名称。
    pub env_name: String,
    /// 运行模式。
    pub mode: CicdRunMode,
    /// 是否全部选中目标均成功。
    pub passed: bool,
    /// 是否被用户中止。
    pub cancelled: bool,
    /// 逐目标结果。
    #[serde(default)]
    pub targets: Vec<TargetRunRecord>,
    /// 截断后的日志尾部（最多 1000 行）。
    #[serde(default)]
    pub log_tail: Vec<String>,
    /// 本次运行日志目录路径。
    #[serde(default)]
    pub log_dir: Option<String>,
    /// 本次运行总日志文件 `run.log` 路径。
    #[serde(default)]
    pub run_log_path: Option<String>,
    /// 本次运行产物目录路径。
    #[serde(default)]
    pub artifact_dir: Option<String>,
}

/// 后台执行期间推送给界面的增量事件。
#[derive(Clone, Debug)]
pub enum CicdEvent {
    /// 一条流式日志。
    Log(String),
    /// 某个目标的阶段/元数据更新。
    Target(Box<TargetRunRecord>),
}

/// 单个待执行目标的运行时入参。
#[derive(Clone, Debug)]
pub struct CicdTargetRequest {
    /// 目标配置。
    pub config: CicdTargetConfig,
    /// 所属仓库主检出根目录（用于创建/移除临时游离工作树或对比安全保护）。
    pub repo_root: PathBuf,
    /// 选定的源码来源（当前工作树、本地分支、开发分支最新或挑提交发布分支）。
    pub source: CicdSource,
    /// 是否同时打包/发布附属产物。
    pub include_extra: bool,
    /// 可选显式指定待发布制品绝对路径（供 `DeployOnly` 直发模式使用）。
    pub explicit_artifact: Option<PathBuf>,
}

/// 一次 CI/CD 执行的运行时路径、轮转与保护上下文。
#[derive(Clone, Debug)]
pub struct CicdRunContext {
    /// 本区并发锁目录路径。
    pub lock_path: PathBuf,
    /// 临时工作树父目录路径。
    pub tmp_root: PathBuf,
    /// 构建日志根目录。
    pub log_root: PathBuf,
    /// 构建产物留存根目录。
    pub artifact_root: PathBuf,
    /// 纯 Rust 内容指纹缓存根目录。
    pub cache_root: PathBuf,
    /// 自动保留最近构建日志份数。
    pub keep_logs: usize,
    /// 自动保留最近构建产物份数。
    pub keep_runs: usize,
    /// 是否处于人工验收保护期（开启时拦截真实发布）。
    pub manual_protected: bool,
    /// 原生 CD 底层工具路径覆写（默认使用系统 `ssh`/`scp`/`curl`/`/usr/bin/expect`）。
    pub cd_tools: CdToolOverrides,
    /// 本机构建工具链环境继承与 `mise` 配置。
    pub toolchain: CicdToolchainConfig,
    /// 以主检出分支构建前是否默认先拉取最新远程代码。
    pub pull_before_primary_build: bool,
    /// 原子整体构建：任一目标失败时自动中止其余在途与排队目标。
    pub fail_fast: bool,
    /// 工作区默认脏分支处理策略。
    pub dirty_branch_policy: DirtyBranchPolicy,
    /// 是否默认强制后端服务先于前端应用完成发布与健康检查。
    pub enforce_backend_before_frontend: bool,
}

impl LocalRegistry {
    /// 读取本区 CI/CD 配置（缺失时返回默认值）。
    pub fn load_cicd_config(&self, key: WorkspaceKey) -> io::Result<CicdWorkspaceConfig> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(CicdWorkspaceConfig::default());
        }
        match read_json::<CicdWorkspaceConfig>(&dir.join("cicd-config.json")) {
            Ok(mut cfg) if cfg.schema_version == 1 => {
                if cfg.environments.is_empty() {
                    cfg.environments = default_environments();
                }
                if cfg.keep_runs == 0 {
                    cfg.keep_runs = default_five();
                }
                if cfg.keep_logs == 0 {
                    cfg.keep_logs = default_thirty();
                }
                Ok(cfg)
            }
            Ok(_) | Err(_) => Ok(CicdWorkspaceConfig::default()),
        }
    }

    /// 原子保存本区 CI/CD 配置。
    pub fn save_cicd_config(&self, key: WorkspaceKey, cfg: &CicdWorkspaceConfig) -> io::Result<()> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let mut clean = cfg.clone();
        clean.schema_version = 1;
        write_json(&dir.join("cicd-config.json"), &clean, true)
    }

    /// 读取本区最近 CI/CD 运行记录（最多 30 条，最新在前）。
    pub fn load_cicd_runs(&self, key: WorkspaceKey) -> io::Result<Vec<CicdRunRecord>> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(Vec::new());
        }
        match read_json::<Vec<CicdRunRecord>>(&dir.join("cicd-runs.json")) {
            Ok(runs) => Ok(runs),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// 追加一条运行记录并保留最近 30 条。
    pub fn append_cicd_run(&self, key: WorkspaceKey, mut rec: CicdRunRecord) -> io::Result<()> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        if rec.log_tail.len() > 1000 {
            let drop_n = rec.log_tail.len() - 1000;
            rec.log_tail.drain(..drop_n);
        }
        let mut runs = self.load_cicd_runs(key).unwrap_or_default();
        runs.insert(0, rec);
        runs.truncate(30);
        write_json(&dir.join("cicd-runs.json"), &runs, true)
    }

    /// 获取本区 CI/CD 并发锁目录路径。
    pub fn cicd_lock_dir(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("cicd.lock")
    }

    /// 获取本区 CI/CD 隔离临时工作树父目录。
    pub fn cicd_tmp_root(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("cicd-tmp")
    }

    /// 获取本区默认 CI/CD 日志根目录。
    pub fn cicd_log_root(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("cicd-logs")
    }

    /// 获取本区默认 CI/CD 产物留存根目录。
    pub fn cicd_artifact_root(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("cicd-artifacts")
    }

    /// 获取本区默认 CI/CD 内容指纹缓存根目录。
    pub fn cicd_cache_root(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("cicd-cache")
    }

    /// 解析本区实际生效的 `(日志根目录, 产物根目录, 缓存根目录)`。
    pub fn resolve_cicd_dirs(
        &self,
        key: WorkspaceKey,
        cfg: &CicdWorkspaceConfig,
    ) -> (PathBuf, PathBuf, PathBuf) {
        let log_root = cfg
            .log_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cicd_log_root(key));
        let artifact_root = cfg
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

/// 从策略读取某字段的覆写字符串列表（单仓 > 工作区 > 预设）。
fn policy_list(policy: Option<&Policy>, repo_rel: &str, field: &str) -> Option<Vec<String>> {
    let p = policy?;
    for layer in [
        p.repositories.get(repo_rel),
        Some(&p.workspace),
        Some(&p.preset),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(ov) = layer.get(field) {
            match ov {
                Override::Set(v) => return Some(v.clone()),
                Override::Clear | Override::Disable => return Some(Vec::new()),
                Override::Inherit | Override::Use(_) => {}
            }
        }
    }
    None
}

/// 只读探测仓库清单并生成默认 CI/CD 目标配置（绝不读取任何密码文件，也不执行脚本）。
pub fn seed_cicd_targets(
    workspace_root: &Path,
    repos: &[(String, PathBuf)],
    policy: Option<&Policy>,
) -> CicdWorkspaceConfig {
    let mut envs = default_environments();
    // 仅探测通用本地发布脚本入口作为默认建议，不读取或导入任何凭据文件。
    let candidate_script = workspace_root.join("deploy").join("deploy-local.sh");
    if candidate_script.is_file() {
        let s = candidate_script.display().to_string();
        for env in &mut envs {
            env.deploy_script = Some(s.clone());
        }
    }
    let mut targets = Vec::new();
    for (rel, root) in repos {
        let mut target = infer_repo_target(rel, root);
        if let Some(cmd) = policy_list(policy, rel, "cicd.build")
            && !cmd.is_empty()
        {
            target.build_cmd = cmd;
        }
        if let Some(art) = policy_list(policy, rel, "cicd.artifact")
            && let Some(first) = art.first()
        {
            target.artifact_path = first.clone();
        }
        if let Some(ecmd) = policy_list(policy, rel, "cicd.extra_build")
            && !ecmd.is_empty()
        {
            target.extra_build_cmd = ecmd;
        }
        if let Some(eart) = policy_list(policy, rel, "cicd.extra_artifact")
            && let Some(first) = eart.first()
        {
            target.extra_artifact_path = first.clone();
            if target.extra_label.is_none() && !first.is_empty() {
                target.extra_label = Some("附属产物".into());
            }
        }
        if let Some(req) = policy_list(policy, rel, "cicd.extra_requires_primary")
            && let Some(v) = req.first()
        {
            target.extra_requires_primary = v != "false" && v != "0";
        }
        if let Some(dep) = policy_list(policy, rel, "cicd.deploy")
            && !dep.is_empty()
        {
            target.deploy_cmd_override = dep;
        }
        if let Some(key) = policy_list(policy, rel, "cicd.target")
            && let Some(first) = key.first()
        {
            target.deploy_target_key = first.clone();
        }
        targets.push(target);
    }
    let mut resources = CicdResources::default();
    if let Some(w) = policy_list(policy, "", "cicd.workers")
        .and_then(|v| v.first().and_then(|s| s.parse::<usize>().ok()))
    {
        resources.build_workers = w.clamp(1, 8);
    }
    if let Some(h) = policy_list(policy, "", "cicd.node_heap_mb")
        .and_then(|v| v.first().and_then(|s| s.parse::<usize>().ok()))
    {
        resources.node_heap_mb = h.clamp(512, 16384);
    }
    let mut cfg = CicdWorkspaceConfig {
        schema_version: 1,
        environments: envs,
        targets,
        resources,
        ..CicdWorkspaceConfig::default()
    };
    let _ = bash_parser::backfill_cd_rules_from_deploy_dir(workspace_root, &mut cfg);
    cfg
}

/// 将已保存的 CI/CD 目标清单与最新已登记仓库对齐（保留用户配置，补充新增仓库）。
pub fn reconcile_cicd_targets(
    mut existing: CicdWorkspaceConfig,
    workspace_root: &Path,
    repos: &[(String, PathBuf)],
    policy: Option<&Policy>,
) -> CicdWorkspaceConfig {
    let seeded = seed_cicd_targets(workspace_root, repos, policy);
    if existing.environments.is_empty() {
        existing.environments = seeded.environments;
    }
    let mut merged = Vec::new();
    for seed in seeded.targets {
        if let Some(old) = existing
            .targets
            .iter()
            .find(|t| t.repo_rel == seed.repo_rel)
        {
            merged.push(old.clone());
        } else {
            merged.push(seed);
        }
    }
    existing.targets = merged;
    let _ = bash_parser::backfill_cd_rules_from_deploy_dir(workspace_root, &mut existing);
    existing
}

/// 构造目标配置的通用默认值。
fn base_target_config(rel: &str, key: String) -> CicdTargetConfig {
    CicdTargetConfig {
        id: key.clone(),
        label: rel.to_owned(),
        repo_rel: rel.to_owned(),
        enabled: false,
        build_cmd: Vec::new(),
        artifact_path: String::new(),
        verify_archive: false,
        extra_label: None,
        extra_enabled: false,
        extra_requires_primary: true,
        extra_build_cmd: Vec::new(),
        extra_artifact_path: String::new(),
        deploy_target_key: key,
        deploy_cmd_override: Vec::new(),
        dev_branch: None,
        remote_name: default_origin(),
        reusable_deploy_dir: None,
        package_as_zip: false,
        verify_required_entry: None,
        verify_entry_pattern: None,
        forbid_symlinks: false,
        use_build_cache: false,
        workers_override: None,
        node_heap_override_mb: None,
        background_io_override: None,
        remote_dest_path: None,
        remote_script_override: None,
        remote_script_args_override: Vec::new(),
        post_deploy_health_url: None,
        pull_before_primary_build: None,
        pre_build_cmd: Vec::new(),
        dirty_branch_policy: None,
        deploy_stage: DeployStage::Auto,
        deploy_order: 0,
        deploy_depends_on: Vec::new(),
        build_depends_on: Vec::new(),
    }
}

/// 根据单个仓库的清单文件推断安全默认构建命令与产物路径。
fn infer_repo_target(rel: &str, root: &Path) -> CicdTargetConfig {
    let key = rel.replace('/', "-");
    let has = |name: &str| root.join(name).exists();
    let mut cfg = base_target_config(rel, key);
    if has("pom.xml") {
        cfg.build_cmd = vec![
            "mvn".into(),
            "-B".into(),
            "clean".into(),
            "package".into(),
            "-Dmaven.compile.fork=true".into(),
            "-Dmaven.test.skip=true".into(),
        ];
        cfg.artifact_path = "target/*.jar".into();
        cfg.verify_archive = true;
    } else if has("package.json") {
        let is_uniapp = has("pages.config.ts")
            || has("manifest.config.ts")
            || root.join("src/manifest.json").exists();
        cfg.build_cmd = if has("pnpm-lock.yaml") {
            vec!["pnpm".into(), "run".into(), "build".into()]
        } else if has("yarn.lock") {
            vec!["yarn".into(), "build".into()]
        } else {
            vec!["npm".into(), "run".into(), "build".into()]
        };
        cfg.verify_archive = true;
        if is_uniapp {
            cfg.artifact_path = "dist/build/dist.zip".into();
            cfg.extra_label = Some("更新包 (WGT)".into());
            cfg.extra_build_cmd = if has("pnpm-lock.yaml") {
                vec!["pnpm".into(), "run".into(), "build:app-android".into()]
            } else {
                vec!["npm".into(), "run".into(), "build:app-android".into()]
            };
            cfg.extra_artifact_path = "dist/build/app".into();
        } else {
            cfg.artifact_path = "dist".into();
            cfg.verify_required_entry = Some("index.html".into());
        }
    } else if has("Cargo.toml") {
        cfg.build_cmd = vec!["cargo".into(), "build".into(), "--release".into()];
        cfg.artifact_path = "target/release".into();
    } else if has("go.mod") {
        cfg.build_cmd = vec!["go".into(), "build".into(), "./...".into()];
        cfg.artifact_path = "bin".into();
    }
    cfg
}

/// RAII 并发锁守卫（基于目录原子创建）。
struct DirLockGuard {
    path: PathBuf,
}

impl DirLockGuard {
    fn acquire(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)
            .map_err(|_| io::Error::other("已有本地 CI/CD 任务在运行，请等待结束或中止后再试"))?;
        Ok(Self { path })
    }
}

impl Drop for DirLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

/// RAII 临时游离工作树清理守卫。
struct TempWorktreeGuard {
    repo_root: PathBuf,
    dir: PathBuf,
}

impl Drop for TempWorktreeGuard {
    fn drop(&mut self) {
        let _ = gitspace_git::remove_detached_worktree(&self.repo_root, &self.dir);
    }
}

/// 格式化单调且唯一的运行 ID 与可读 UTC 时间标签。
fn now_stamp() -> (String, String) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let run_id = format!("run-{secs}-{millis:03}-{seq}");
    let day_secs = secs % 86400;
    let h = day_secs / 3600;
    let m = (day_secs % 3600) / 60;
    let s = day_secs % 60;
    let label = format!("{h:02}:{m:02}:{s:02} UTC");
    (run_id, label)
}

/// 校验外部配置文件 Unix 权限为 `0600`。
fn check_config_0600(path: &str) -> io::Result<()> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("外部配置文件不存在 · {path}"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(p)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(io::Error::other(format!(
                "外部配置文件权限须为 0600（当前 {:o}）· {path}",
                mode
            )));
        }
    }
    Ok(())
}

/// 替换结构化参数模板占位符（跳过因 `dry_run_flag` 为空产生的空项）。
#[allow(clippy::too_many_arguments)]
fn expand_deploy_args(
    template: &[String],
    env_id: &str,
    target_key: &str,
    artifact: &str,
    extra: &str,
    worktree: &str,
    branch: &str,
    commit: &str,
    dry_run: bool,
) -> Vec<String> {
    let flag = if dry_run { "--dry-run" } else { "" };
    let mut out = Vec::new();
    for item in template {
        let replaced = item
            .replace("{env}", env_id)
            .replace("{target}", target_key)
            .replace("{artifact}", artifact)
            .replace("{extra_artifact}", extra)
            .replace("{worktree}", worktree)
            .replace("{branch}", branch)
            .replace("{commit}", commit)
            .replace("{dry_run_flag}", flag);
        if item == "{dry_run_flag}" && replaced.is_empty() {
            continue;
        }
        out.push(replaced);
    }
    out
}

/// 从失败命令的退出状态与末尾输出中提取高信噪比、脱敏、可操作的中文诊断摘要。
pub(crate) fn summarize_command_failure(
    prog: &str,
    status: std::process::ExitStatus,
    stderr_tail: &[String],
    combined_tail: &[String],
) -> String {
    let mut exit_label = match status.code() {
        Some(c) => format!("退出码 {c}"),
        None => "异常终止".to_owned(),
    };
    let mut signal_hint = String::new();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            exit_label = match sig {
                9 => "被信号 SIGKILL (9) 终止".to_owned(),
                15 => "被信号 SIGTERM (15) 终止".to_owned(),
                _ => format!("被信号 {sig} 终止"),
            };
            if sig == 9 {
                signal_hint =
                    "（提示：进程被系统强制杀死，可能因内存不足 OOM，可降低并发数或调大堆上限）"
                        .to_owned();
            }
        }
    }

    let is_noise = |s: &str| -> bool {
        let t = s.trim();
        let low = t.to_ascii_lowercase();
        t.is_empty()
            || t == "undefined"
            || low.starts_with("exit status ")
            || low.starts_with("npm err! lifecycle")
            || low.starts_with("npm err! code elifecycle")
            || t.starts_with("---")
            || t.starts_with("===")
    };
    let is_high_signal = |s: &str| -> bool {
        let low = s.to_ascii_lowercase();
        s.contains("ERR_")
            || s.contains("[ERROR]")
            || low.contains("error:")
            || low.contains("error[")
            || low.contains("fatal:")
            || low.contains("exception")
            || low.contains("not found")
            || low.contains("no such file")
            || low.contains("permission denied")
            || low.contains("enoent")
            || low.contains("eacces")
            || low.contains("econnrefused")
            || low.contains("outofmemory")
            || low.contains("heap out of memory")
            || (low.contains("warn") && low.contains("missing"))
            || low.contains("failed to compile")
            || low.contains("build failure")
    };

    let mut picked: Vec<String> = Vec::new();
    let collect = |src: &[String], dst: &mut Vec<String>, high_only: bool| {
        for raw in src.iter().rev() {
            let clean = gitspace_domain::strip_ansi_and_control(raw)
                .trim()
                .to_owned();
            if is_noise(&clean) {
                continue;
            }
            if high_only && !is_high_signal(&clean) {
                continue;
            }
            if dst.iter().any(|x| x == &clean) {
                continue;
            }
            dst.push(clean);
            if dst.len() >= 2 {
                return;
            }
        }
    };

    collect(stderr_tail, &mut picked, true);
    if picked.len() < 2 {
        collect(combined_tail, &mut picked, true);
    }
    if picked.is_empty() {
        collect(stderr_tail, &mut picked, false);
    }
    if picked.is_empty() {
        collect(combined_tail, &mut picked, false);
    }
    picked.reverse();

    let joined_raw = picked.join(" | ");
    let joined_lower = joined_raw.to_ascii_lowercase();
    let hint = if !signal_hint.is_empty() {
        signal_hint
    } else if joined_lower.contains("node_modules missing")
        || (joined_lower.contains("command \"") && joined_lower.contains("\" not found"))
    {
        "（提示：当前构建目录缺少依赖，请先执行依赖安装或核对所选工作树目录）".to_owned()
    } else if joined_lower.contains("can't find stylesheet to import")
        || joined_lower.contains("cannot find module")
    {
        "（提示：Monorepo 工作区内部依赖可能尚未构建，请检查 build:deps 或在目标配置中填写前置构建命令）".to_owned()
    } else if joined_lower.contains("no such file or directory") || status.code() == Some(127) {
        "（提示：命令或文件不存在，请检查「工具链 / mise」配置与命令参数）".to_owned()
    } else if joined_lower.contains("heap out of memory")
        || joined_lower.contains("outofmemoryerror")
    {
        "（提示：内存不足，请降低并发目标数或调大 Node/JVM 堆上限）".to_owned()
    } else if joined_lower.contains("permission denied") || status.code() == Some(126) {
        "（提示：权限不足，请检查文件可执行权限或目录归属）".to_owned()
    } else {
        String::new()
    };

    let detail = if joined_raw.len() <= 320 {
        joined_raw
    } else {
        let mut end = 320;
        while end > 0 && !joined_raw.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &joined_raw[..end])
    };

    if detail.is_empty() {
        format!("「{prog}」执行失败（{exit_label}，无附加输出）{hint}")
    } else {
        format!("执行失败（{exit_label}）：{detail}{hint}")
    }
}

/// 在 Unix 上为子进程创建独立进程组，便于中止时一次性终止整棵子进程树。
pub(crate) fn configure_child_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// 强制终止子进程及其整个进程组，防止孙进程持续占用 stdout/stderr 管道导致等待卡顿。
pub(crate) fn terminate_child_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 1 {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 判断用户主动中止或原子失败快速中止标志是否已置位。
pub(crate) fn is_aborted(cancel: &AtomicBool, fail_abort: Option<&AtomicBool>) -> bool {
    cancel.load(Ordering::Acquire) || fail_abort.is_some_and(|f| f.load(Ordering::Acquire))
}

/// 构造组合取消标志视图（用于向 Git 原语传入单原子标志）。
struct CombinedCancelGuard {
    combined: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CombinedCancelGuard {
    fn spawn(cancel: Arc<AtomicBool>, fail_abort: Arc<AtomicBool>) -> Self {
        let combined = Arc::new(AtomicBool::new(is_aborted(&cancel, Some(&fail_abort))));
        let done = Arc::new(AtomicBool::new(false));
        let c_out = Arc::clone(&combined);
        let d_flag = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            while !d_flag.load(Ordering::Acquire) {
                if cancel.load(Ordering::Acquire) || fail_abort.load(Ordering::Acquire) {
                    c_out.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        });
        Self {
            combined,
            done,
            handle: Some(handle),
        }
    }

    fn flag(&self) -> &AtomicBool {
        &self.combined
    }
}

impl Drop for CombinedCancelGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 判定 `node_modules` 是否完整可用（避免中断/半截安装后永久跳过依赖安装）。
fn is_node_modules_ready(work_dir: &Path) -> bool {
    let nm = work_dir.join("node_modules");
    if !nm.is_dir() {
        return false;
    }
    let has_entry = fs::read_dir(&nm)
        .ok()
        .is_some_and(|mut it| it.next().is_some());
    if !has_entry {
        return false;
    }
    if work_dir.join("pnpm-lock.yaml").is_file() && !nm.join(".modules.yaml").is_file() {
        return false;
    }
    if work_dir.join("package-lock.json").is_file() && !nm.join(".package-lock.json").is_file() {
        return false;
    }
    true
}

/// 判断脚本内容是否包含复合 shell 运算符（复合命令不宜盲目追加子工具参数）。
fn is_compound_shell_script(script: &str) -> bool {
    script.contains("&&") || script.contains("||") || script.contains(';') || script.contains('|')
}

/// 探测 JS/pnpm Monorepo 构建前需要自动补齐的依赖安装或工作区预构建命令（100% 通用，零客户硬编码）。
pub(crate) fn resolve_js_preflight_commands(
    work_dir: &Path,
    build_cmd: &[String],
    pre_build_cmd: &[String],
    workers: usize,
) -> Vec<(String, Vec<String>)> {
    let mut steps = Vec::new();
    let Some(raw_prog) = build_cmd.first() else {
        return steps;
    };
    let prog_name = Path::new(raw_prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw_prog.as_str())
        .to_ascii_lowercase();
    let prog_base = prog_name
        .strip_suffix(".cmd")
        .or_else(|| prog_name.strip_suffix(".exe"))
        .unwrap_or(&prog_name);
    let is_js_pm = matches!(prog_base, "pnpm" | "npm" | "yarn");
    let is_yarn_pnp = work_dir.join(".pnp.cjs").is_file() || work_dir.join(".pnp.mjs").is_file();

    // 1. 缺失或不完整 node_modules 时自动补齐依赖安装（跳过 Yarn PnP，保留显式包管理器路径）
    if is_js_pm
        && !is_yarn_pnp
        && work_dir.join("package.json").is_file()
        && !is_node_modules_ready(work_dir)
    {
        let install_argv = if work_dir.join("pnpm-lock.yaml").is_file() {
            let bin = if prog_base == "pnpm" {
                raw_prog.clone()
            } else {
                "pnpm".into()
            };
            vec![
                bin,
                "install".into(),
                "--frozen-lockfile".into(),
                "--prefer-offline".into(),
            ]
        } else if work_dir.join("yarn.lock").is_file() {
            let bin = if prog_base == "yarn" {
                raw_prog.clone()
            } else {
                "yarn".into()
            };
            let flag = if work_dir.join(".yarnrc.yml").is_file() {
                "--immutable"
            } else {
                "--frozen-lockfile"
            };
            vec![bin, "install".into(), flag.into()]
        } else if work_dir.join("package-lock.json").is_file() {
            let bin = if prog_base == "npm" {
                raw_prog.clone()
            } else {
                "npm".into()
            };
            vec![bin, "ci".into()]
        } else {
            vec![raw_prog.clone(), "install".into()]
        };
        steps.push(("安装缺失依赖".into(), install_argv));
    }

    // 2. 显式前置构建命令优先；否则探测 pnpm 单包过滤构建是否需要预构建 build:deps
    if !pre_build_cmd.is_empty() {
        steps.push(("执行前置构建".into(), pre_build_cmd.to_vec()));
        return steps;
    }

    if prog_base == "pnpm" && work_dir.join("pnpm-workspace.yaml").is_file() {
        let mut filters: Vec<&str> = Vec::new();
        let mut args_iter = build_cmd[1..].iter();
        let mut script_name: Option<&str> = None;
        let mut saw_run = false;
        while let Some(arg) = args_iter.next() {
            if arg == "-F" || arg == "--filter" {
                if let Some(val) = args_iter.next() {
                    filters.push(val.as_str());
                }
            } else if let Some(rest) = arg
                .strip_prefix("--filter=")
                .or_else(|| arg.strip_prefix("-F="))
            {
                filters.push(rest);
            } else if arg == "-C" || arg == "--dir" {
                let _ = args_iter.next();
            } else if arg == "run" {
                saw_run = true;
            } else if script_name.is_none() && (saw_run || !arg.starts_with('-')) {
                script_name = Some(arg.as_str());
            }
        }
        let targets_build_script = script_name
            .is_some_and(|s| s != "build:deps" && s.to_ascii_lowercase().contains("build"));
        let has_single_pkg_filter = !filters.is_empty()
            && filters.iter().all(|f| !f.trim().is_empty())
            && !filters.iter().any(|f| f.trim().ends_with("..."));
        if has_single_pkg_filter
            && targets_build_script
            && let Ok(raw_pkg) = fs::read_to_string(work_dir.join("package.json"))
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw_pkg)
            && let Some(deps_script) = val
                .get("scripts")
                .and_then(|s| s.get("build:deps"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let mut argv = vec![raw_prog.clone(), "run".into(), "build:deps".into()];
            if deps_script.contains("turbo")
                && !deps_script.contains("--concurrency")
                && !is_compound_shell_script(deps_script)
            {
                argv.push(format!("--concurrency={}", workers.clamp(1, 8)));
            }
            steps.push(("预构建工作区依赖".into(), argv));
        }
    }

    steps
}

/// 受控执行单个外部命令并实时逐行回传输出，支持独立日志文件、工具链环境注入、进程组隔离与协作式取消。
#[allow(clippy::too_many_arguments)]
fn run_streaming_cmd(
    argv: &[String],
    cwd: &Path,
    resources: &CicdResources,
    target_cfg: Option<&CicdTargetConfig>,
    toolchain: &CicdToolchainConfig,
    extra_tool_bins: &[PathBuf],
    target_log: Option<&Path>,
    is_build: bool,
    scrubber: &SecretScrubber,
    cancel: &Arc<AtomicBool>,
    fail_abort: Option<&Arc<AtomicBool>>,
    log: &dyn Fn(String),
) -> io::Result<()> {
    if is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }
    let (raw_prog, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "命令为空"))?;
    let (effective_path, mut tool_env) =
        build_effective_toolchain_env_for_dir(toolchain, extra_tool_bins, Some(cwd));

    let mut target_file: Option<File> =
        target_log.and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok());

    let prog = if raw_prog.contains('/') {
        let p = Path::new(raw_prog);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        if !candidate.is_file() {
            let msg = scrubber.scrub(&format!(
                "未找到可执行命令或脚本「{raw_prog}」（已按工作目录解析：{}）",
                candidate.display()
            ));
            if let Some(ref mut f) = target_file {
                let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
                let _ = writeln!(
                    f,
                    "[GitSpace] 执行命令: {}",
                    scrubber.scrub(&argv.join(" "))
                );
                let _ = writeln!(f, "[GitSpace] {msg}");
                let _ = f.flush();
            }
            return Err(io::Error::new(io::ErrorKind::NotFound, msg));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&candidate)?.permissions().mode();
            if mode & 0o111 == 0 {
                let msg = scrubber.scrub(&format!(
                    "脚本或命令「{raw_prog}」缺少可执行权限（chmod +x）· {}",
                    candidate.display()
                ));
                if let Some(ref mut f) = target_file {
                    let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
                    let _ = writeln!(
                        f,
                        "[GitSpace] 执行命令: {}",
                        scrubber.scrub(&argv.join(" "))
                    );
                    let _ = writeln!(f, "[GitSpace] {msg}");
                    let _ = f.flush();
                }
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, msg));
            }
        }
        candidate.display().to_string()
    } else {
        let candidate = resolve_executable_in_path(raw_prog, &effective_path);
        if !candidate.contains('/') || !Path::new(&candidate).is_file() {
            let msg = scrubber.scrub(&format!(
                "未找到可执行命令「{raw_prog}」（已在登录 Shell / mise / 自定义工具目录的 PATH 中搜索；请点击「工具链 / mise」检查配置或安装）"
            ));
            if let Some(ref mut f) = target_file {
                let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
                let _ = writeln!(
                    f,
                    "[GitSpace] 执行命令: {}",
                    scrubber.scrub(&argv.join(" "))
                );
                let _ = writeln!(f, "[GitSpace] {msg}");
                let _ = f.flush();
            }
            return Err(io::Error::new(io::ErrorKind::NotFound, msg));
        }
        candidate
    };

    if let Some(ref mut f) = target_file {
        let cmd_line = scrubber.scrub(&format!("{prog} {}", args.join(" ")));
        let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
        let _ = writeln!(f, "[GitSpace] 执行命令: {cmd_line}");
        let _ = f.flush();
    }

    let use_taskpolicy = is_build
        && cfg!(target_os = "macos")
        && target_cfg.and_then(|t| t.background_io_override) == Some(true)
        && Path::new("/usr/sbin/taskpolicy").is_file();

    let mut cmd = if is_build && resources.background_nice && cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/nice");
        c.arg("-n").arg("10");
        if use_taskpolicy {
            c.arg("/usr/sbin/taskpolicy").arg("-b");
        }
        c.arg(&prog).args(args);
        c
    } else if use_taskpolicy {
        let mut c = Command::new("/usr/sbin/taskpolicy");
        c.arg("-b").arg(&prog).args(args);
        c
    } else {
        let mut c = Command::new(&prog);
        c.args(args);
        c
    };

    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if is_build {
        let workers = target_cfg
            .and_then(|t| t.workers_override)
            .unwrap_or(resources.build_workers)
            .clamp(1, 8)
            .to_string();
        let node_heap = target_cfg
            .and_then(|t| t.node_heap_override_mb)
            .unwrap_or(resources.node_heap_mb)
            .clamp(512, 16384);
        let existing_node = tool_env
            .get("NODE_OPTIONS")
            .cloned()
            .or_else(|| std::env::var("NODE_OPTIONS").ok())
            .unwrap_or_default();
        let node_opts = if existing_node.contains("max-old-space-size") {
            existing_node
        } else {
            format!("{existing_node} --max-old-space-size={node_heap}")
                .trim()
                .to_owned()
        };
        tool_env.insert("NODE_OPTIONS".into(), node_opts);
        tool_env.insert("UV_THREADPOOL_SIZE".into(), workers.clone());
        tool_env.insert("GOMAXPROCS".into(), workers.clone());
        tool_env.insert("RAYON_NUM_THREADS".into(), workers);
        let existing_maven = tool_env
            .get("MAVEN_OPTS")
            .cloned()
            .or_else(|| std::env::var("MAVEN_OPTS").ok())
            .unwrap_or_default();
        if !existing_maven.contains("-Xmx") {
            let maven_opts = format!("{existing_maven} -Xmx{}m", resources.jvm_heap_mb)
                .trim()
                .to_owned();
            tool_env.insert("MAVEN_OPTS".into(), maven_opts);
        }
    }

    tool_env.insert("PATH".into(), effective_path);
    for (k, v) in tool_env {
        cmd.env(k, v);
    }

    configure_child_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动命令「{prog}」· {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let log_buf = Arc::new(Mutex::new(Vec::<(bool, String)>::new()));
    let mut handles = Vec::new();
    if let Some(out) = stdout {
        let buf = Arc::clone(&log_buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut b) = buf.lock() {
                    b.push((false, clean));
                }
            }
        }));
    }
    if let Some(err) = stderr {
        let buf = Arc::clone(&log_buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut b) = buf.lock() {
                    b.push((true, clean));
                }
            }
        }));
    }
    let mut stderr_tail: VecDeque<String> = VecDeque::with_capacity(40);
    let mut combined_tail: VecDeque<String> = VecDeque::with_capacity(60);
    let mut record_line = |is_err: bool, raw_line: &str| {
        let line = scrubber.scrub(raw_line);
        if let Some(ref mut f) = target_file {
            let _ = writeln!(f, "{line}");
        }
        if combined_tail.len() >= 60 {
            combined_tail.pop_front();
        }
        combined_tail.push_back(line.clone());
        if is_err {
            if stderr_tail.len() >= 40 {
                stderr_tail.pop_front();
            }
            stderr_tail.push_back(line.clone());
        }
        log(line);
    };
    let drain_batch = |buf: &Arc<Mutex<Vec<(bool, String)>>>| -> Vec<(bool, String)> {
        buf.lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    };
    let status = loop {
        if is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
            terminate_child_process_group(&mut child);
            for h in handles {
                let _ = h.join();
            }
            let msg = if cancel.load(Ordering::Acquire) {
                "已中止"
            } else {
                "因其他目标失败已自动中止"
            };
            return Err(io::Error::new(io::ErrorKind::Interrupted, msg));
        }
        for (is_err, line) in drain_batch(&log_buf) {
            record_line(is_err, &line);
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    for h in handles {
        let _ = h.join();
    }
    for (is_err, line) in drain_batch(&log_buf) {
        record_line(is_err, &line);
    }
    if !status.success() {
        let stderr_slice: Vec<String> = stderr_tail.into_iter().collect();
        let combined_slice: Vec<String> = combined_tail.into_iter().collect();
        let summary = scrubber.scrub(&summarize_command_failure(
            raw_prog,
            status,
            &stderr_slice,
            &combined_slice,
        ));
        if let Some(ref mut f) = target_file {
            let _ = writeln!(f, "[GitSpace] {summary}");
            let _ = f.flush();
        }
        return Err(io::Error::other(summary));
    }
    if let Some(ref mut f) = target_file {
        let _ = f.flush();
    }
    Ok(())
}

/// 格式化字节大小供界面展示。
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// 校验独立部署目录未指向主开发仓本身（避免 `allow_clean_reset` 误删开发代码）。
fn ensure_safe_reusable_dir(
    deploy_dir: &Path,
    repo_root: &Path,
    allow_reset: bool,
) -> io::Result<()> {
    if !allow_reset {
        return Ok(());
    }
    let dep_canon = deploy_dir
        .canonicalize()
        .unwrap_or_else(|_| deploy_dir.to_path_buf());
    let repo_canon = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    if dep_canon == repo_canon {
        return Err(io::Error::other(
            "安全拦截：禁止对主开发仓根目录执行独立部署目录清理重置（请配置未纳管的独立部署目录）",
        ));
    }
    Ok(())
}

/// 将应用层 `ReleaseCheckoutStrategy` 转换为 Git 原语 `ReleaseCheckoutMode`。
fn to_git_checkout_mode(
    strategy: &ReleaseCheckoutStrategy,
    repo_root: &Path,
    tmp_dir: &Path,
) -> io::Result<ReleaseCheckoutMode> {
    match strategy {
        ReleaseCheckoutStrategy::ReusableDeployDir {
            path,
            allow_clean_reset,
        } => {
            ensure_safe_reusable_dir(path, repo_root, *allow_clean_reset)?;
            Ok(ReleaseCheckoutMode::ReusableDir {
                dir: path.clone(),
                allow_clean_reset: *allow_clean_reset,
            })
        }
        ReleaseCheckoutStrategy::IsolatedWorktree { .. } => Ok(ReleaseCheckoutMode::TempWorktree {
            dir: tmp_dir.to_path_buf(),
        }),
        ReleaseCheckoutStrategy::InPlaceCheckout => Ok(ReleaseCheckoutMode::InPlace),
    }
}

/// 单个目标完成源准备后的返回元组别名。
type SourcePrepOutput = (
    PathBuf,
    Option<TempWorktreeGuard>,
    Option<(PathBuf, String)>,
);

/// 单个目标完成源准备与构建后的上下文。
struct PreparedTarget {
    idx: usize,
    work_dir: PathBuf,
    artifact: Option<PathBuf>,
    extra_artifact: Option<PathBuf>,
    tmp_guard: Option<TempWorktreeGuard>,
    /// 若 `keep_branch == false`，保存 `(目标仓目录, 分支名)` 供释放工作树后安全删除。
    cleanup_branch: Option<(PathBuf, String)>,
}

/// 释放临时工作树与可选临时发布分支（严格保证先删树再删分支）。
fn cleanup_prepared(items: Vec<PreparedTarget>) {
    for mut item in items {
        drop(item.tmp_guard.take());
        if let Some((repo_dir, branch)) = item.cleanup_branch.take() {
            let _ = detach_head(&item.work_dir);
            let _ = delete_local_branch(&repo_dir, &branch);
        }
    }
}

/// 兼容旧调用签名的五段式本地 CI/CD 执行入口。
#[allow(clippy::too_many_arguments)]
pub fn execute_cicd_run(
    lock_path: PathBuf,
    tmp_root: PathBuf,
    env: DeployEnv,
    mode: CicdRunMode,
    resources: CicdResources,
    requests: Vec<CicdTargetRequest>,
    manual_protected: bool,
    cancel: Arc<AtomicBool>,
    on_event: &(dyn Fn(CicdEvent) + Send + Sync),
) -> CicdRunRecord {
    let base_parent = lock_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| tmp_root.clone());
    let ctx = CicdRunContext {
        lock_path,
        tmp_root,
        log_root: base_parent.join("cicd-logs"),
        artifact_root: base_parent.join("cicd-artifacts"),
        cache_root: base_parent.join("cicd-cache"),
        keep_logs: default_thirty(),
        keep_runs: default_five(),
        manual_protected,
        cd_tools: CdToolOverrides::default(),
        toolchain: CicdToolchainConfig::default(),
        pull_before_primary_build: false,
        fail_fast: true,
        dirty_branch_policy: DirtyBranchPolicy::default(),
        enforce_backend_before_frontend: true,
    };
    execute_cicd_run_with_context(ctx, env, mode, resources, requests, cancel, on_event)
}

/// 执行带真并发构建池、分目标日志、轮转与内容指纹缓存的五段式本地 CI/CD 流水线（应在后台线程调用）。
pub fn execute_cicd_run_with_context(
    ctx: CicdRunContext,
    env: DeployEnv,
    mode: CicdRunMode,
    resources: CicdResources,
    requests: Vec<CicdTargetRequest>,
    cancel: Arc<AtomicBool>,
    on_event: &(dyn Fn(CicdEvent) + Send + Sync),
) -> CicdRunRecord {
    let (run_id, started_at) = now_stamp();
    let _ = prune_old_entries(&ctx.log_root, ctx.keep_logs.max(1), "run-");
    let _ = prune_old_entries(&ctx.artifact_root, ctx.keep_runs.max(1), "run-");
    let run_artifact_dir = ctx.artifact_root.join(&run_id);
    let writer = RunLogWriter::create(&ctx.log_root, &run_id)
        .ok()
        .map(Arc::new);

    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let scrubber_slot: Arc<Mutex<Arc<SecretScrubber>>> =
        Arc::new(Mutex::new(Arc::new(SecretScrubber::default())));
    let emit_log = |line: String| {
        let scrubbed = scrubber_slot.lock().map(|s| s.scrub(&line)).unwrap_or(line);
        if let Some(ref w) = writer {
            w.append_run(&scrubbed);
        }
        if let Ok(mut buf) = logs.lock() {
            if buf.len() >= 1000 {
                let drop_n = buf.len() - 999;
                buf.drain(..drop_n);
            }
            buf.push(scrubbed.clone());
        }
        on_event(CicdEvent::Log(scrubbed));
    };

    let records = Arc::new(Mutex::new(
        requests
            .iter()
            .map(|r| TargetRunRecord {
                id: r.config.id.clone(),
                repo_rel: r.config.repo_rel.clone(),
                label: r.config.label.clone(),
                source_label: r.source.label(),
                stage: TargetStage::Pending,
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    ));

    let emit_target = |idx: usize, rec: &TargetRunRecord| {
        if let Ok(mut list) = records.lock()
            && let Some(slot) = list.get_mut(idx)
        {
            *slot = rec.clone();
        }
        on_event(CicdEvent::Target(Box::new(rec.clone())));
    };

    let emit_failure_summary = || {
        let failed: Vec<(String, String)> = records
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|r| r.stage == TargetStage::Failed)
                    .map(|r| {
                        (
                            r.label.clone(),
                            r.error
                                .clone()
                                .unwrap_or_else(|| "未知错误（请查看目标日志）".into()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !failed.is_empty() {
            emit_log("=== 失败诊断汇总 ===".into());
            for (label, err) in failed {
                emit_log(format!("[{label}] {err}"));
            }
        }
    };

    let finish = |passed: bool, cancelled: bool| -> CicdRunRecord {
        // 终态硬不变量：任何已完成记录不得残留进行中/未决阶段的目标。
        let mut converged: Vec<TargetRunRecord> = Vec::new();
        if let Ok(mut list) = records.lock() {
            for rec in list.iter_mut() {
                if matches!(
                    rec.stage,
                    TargetStage::Pending
                        | TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Verifying
                        | TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Deploying
                ) {
                    rec.stage = if cancelled {
                        TargetStage::Cancelled
                    } else if passed {
                        TargetStage::Passed
                    } else {
                        TargetStage::Skipped
                    };
                    if rec.error.is_none() && !passed {
                        rec.error = Some(if cancelled {
                            "用户中止，已结束该目标".into()
                        } else {
                            "因前序目标失败已跳过（运行已结束）".into()
                        });
                    }
                    converged.push(rec.clone());
                }
            }
        }
        for rec in converged {
            on_event(CicdEvent::Target(Box::new(rec)));
        }
        if !passed && !cancelled {
            emit_failure_summary();
        }
        let final_records = records.lock().map(|v| v.clone()).unwrap_or_default();
        let log_tail = logs.lock().map(|v| v.clone()).unwrap_or_default();
        let record = CicdRunRecord {
            run_id: run_id.clone(),
            started_at: started_at.clone(),
            env_id: env.id.clone(),
            env_name: env.name.clone(),
            mode,
            passed,
            cancelled,
            targets: final_records,
            log_tail,
            log_dir: writer.as_ref().map(|w| w.run_dir.display().to_string()),
            run_log_path: writer
                .as_ref()
                .map(|w| w.run_log_path.display().to_string()),
            artifact_dir: Some(run_artifact_dir.display().to_string()),
        };
        if let Some(ref w) = writer {
            w.write_manifest(&record);
        }
        record
    };

    emit_log(format!(
        "=== 开始 {} · 环境「{}」· 目标 {} 个 · 并发 {} ===",
        mode.label(),
        env.name,
        requests.len(),
        resources.build_jobs.clamp(1, 8)
    ));

    if matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly) && ctx.manual_protected
    {
        let msg = "当前处于人工验收保护期，已拦截真实发布（仍可使用预演或仅构建）".to_owned();
        emit_log(format!("[拦截] {msg}"));
        for idx in 0..requests.len() {
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            rec.stage = TargetStage::Skipped;
            rec.error = Some(msg.clone());
            emit_target(idx, &rec);
        }
        return finish(false, false);
    }

    let _lock = if mode != CicdRunMode::DryRun {
        match DirLockGuard::acquire(ctx.lock_path.clone()) {
            Ok(g) => Some(g),
            Err(e) => {
                let msg = e.to_string();
                emit_log(format!("[错误] {msg}"));
                for idx in 0..requests.len() {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Preflight);
                    rec.error = Some(msg.clone());
                    emit_target(idx, &rec);
                }
                return finish(false, false);
            }
        }
    } else {
        None
    };

    if let Some(cfg_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty())
        && env.require_0600
        && let Err(e) = check_config_0600(cfg_path)
    {
        let msg = e.to_string();
        emit_log(format!("[预检失败] {msg}"));
        for idx in 0..requests.len() {
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            rec.stage = TargetStage::Failed;
            rec.failed_stage = Some(TargetStage::Preflight);
            rec.error = Some(msg.clone());
            emit_target(idx, &rec);
        }
        return finish(false, false);
    }

    // 加载外部 `.conf` 中的内存凭据并激活全局日志脱敏（密码绝不落盘或进日志）。
    let extra_tool_bins: Vec<PathBuf> = env
        .config_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|p| read_conf_tool_bins(Path::new(p)))
        .unwrap_or_default();
    let mut env_creds = EnvServerCredentials::default();
    if let Some(ref server) = env.server {
        if let Some(cfg_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty()) {
            let prefix = normalize_conf_prefix(&server.conf_prefix, &env.id);
            match load_env_from_conf(Path::new(cfg_path), &prefix, env.require_0600) {
                Ok((_, loaded)) => {
                    env_creds = loaded;
                }
                Err(e) if mode != CicdRunMode::DryRun => {
                    let msg = format!("读取外部凭据配置失败 · {e}");
                    emit_log(format!("[预检失败] {msg}"));
                    for idx in 0..requests.len() {
                        let mut rec = records
                            .lock()
                            .ok()
                            .and_then(|l| l.get(idx).cloned())
                            .unwrap_or_default();
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Preflight);
                        rec.error = Some(msg.clone());
                        emit_target(idx, &rec);
                    }
                    return finish(false, false);
                }
                Err(_) => {}
            }
        }
        let scrubber = Arc::new(SecretScrubber::from_credentials(&env_creds));
        if let Ok(mut slot) = scrubber_slot.lock() {
            *slot = Arc::clone(&scrubber);
        }

        let has_native_cd_target = requests
            .iter()
            .any(|r| r.config.deploy_cmd_override.is_empty());
        if has_native_cd_target {
            if mode == CicdRunMode::DryRun {
                if let Err(e) = validate_server_ssh_config(server) {
                    let msg = format!("服务器 SSH 配置校验失败 · {e}");
                    emit_log(format!("[预检失败] {msg}"));
                    for idx in 0..requests.len() {
                        let mut rec = records
                            .lock()
                            .ok()
                            .and_then(|l| l.get(idx).cloned())
                            .unwrap_or_default();
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Preflight);
                        rec.error = Some(msg.clone());
                        emit_target(idx, &rec);
                    }
                    return finish(false, false);
                }
                for (ridx, req) in requests.iter().enumerate() {
                    if !req.config.deploy_cmd_override.is_empty() {
                        continue;
                    }
                    if let Err(e) = cd::validate_cd_target_plan(server, &env.id, &req.config) {
                        let msg = format!("CD 合约预检失败 · {e}");
                        emit_log(format!("[预检失败][{}] {msg}", req.config.repo_rel));
                        for idx in 0..requests.len() {
                            let mut rec = records
                                .lock()
                                .ok()
                                .and_then(|l| l.get(idx).cloned())
                                .unwrap_or_default();
                            if idx == ridx {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                            } else {
                                rec.stage = TargetStage::Skipped;
                                rec.error = Some(format!(
                                    "因目标「{}」CD 合约预检未通过已跳过",
                                    req.config.label
                                ));
                            }
                            emit_target(idx, &rec);
                        }
                        return finish(false, false);
                    }
                }
            } else if matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly) {
                for (ridx, req) in requests.iter().enumerate() {
                    if !req.config.deploy_cmd_override.is_empty() {
                        continue;
                    }
                    if let Err(e) = cd::validate_cd_target_plan(server, &env.id, &req.config) {
                        let msg = format!("CD 合约预检失败 · {e}");
                        emit_log(format!("[预检失败][{}] {msg}", req.config.repo_rel));
                        for idx in 0..requests.len() {
                            let mut rec = records
                                .lock()
                                .ok()
                                .and_then(|l| l.get(idx).cloned())
                                .unwrap_or_default();
                            if idx == ridx {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                            } else {
                                rec.stage = TargetStage::Skipped;
                                rec.error = Some(format!(
                                    "因目标「{}」CD 合约预检未通过已跳过",
                                    req.config.label
                                ));
                            }
                            emit_target(idx, &rec);
                        }
                        return finish(false, false);
                    }
                }
                emit_log(format!(
                    "[远端预检] 正在校验 {}@{}:{}…",
                    server.user.trim(),
                    server.host.trim(),
                    server.port
                ));
                if let Err(e) = preflight_remote_server(
                    server,
                    &env_creds,
                    &ctx.cd_tools,
                    &scrubber,
                    &cancel,
                    &|line| emit_log(format!("[远端预检] {line}")),
                ) {
                    let msg = e.to_string();
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    emit_log(format!("[远端预检失败] {msg}"));
                    for idx in 0..requests.len() {
                        let mut rec = records
                            .lock()
                            .ok()
                            .and_then(|l| l.get(idx).cloned())
                            .unwrap_or_default();
                        rec.stage = if is_int {
                            TargetStage::Cancelled
                        } else {
                            rec.failed_stage = Some(TargetStage::Preflight);
                            TargetStage::Failed
                        };
                        rec.error = Some(msg.clone());
                        emit_target(idx, &rec);
                    }
                    return finish(false, is_int);
                }
                emit_log("[远端预检] 通过".into());
            }
        }
    }
    let active_scrubber = scrubber_slot
        .lock()
        .map(|s| Arc::clone(&s))
        .unwrap_or_else(|_| Arc::new(SecretScrubber::default()));

    // 每仓 Git 准备串行锁，避免多目标共享同一仓库时竞争 `.git/index.lock`。
    let mut repo_locks: BTreeMap<PathBuf, Arc<Mutex<()>>> = BTreeMap::new();
    for req in &requests {
        let lock_key = match &req.source {
            CicdSource::DevBranchLatest {
                checkout_strategy: ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                ..
            }
            | CicdSource::SelectiveReleaseBranch {
                checkout_strategy: ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                ..
            } => path.canonicalize().unwrap_or_else(|_| path.clone()),
            _ => req
                .repo_root
                .canonicalize()
                .unwrap_or_else(|_| req.repo_root.clone()),
        };
        repo_locks
            .entry(lock_key)
            .or_insert_with(|| Arc::new(Mutex::new(())));
    }

    // 预检编排计划：校验构建与发布依赖无环，提前输出拓扑波次摘要。
    let target_refs: Vec<&CicdTargetConfig> = requests.iter().map(|r| &r.config).collect();
    let build_plan =
        match pipeline::resolve_build_plan(&target_refs, ctx.enforce_backend_before_frontend) {
            Ok(p) => p,
            Err(msg) => {
                emit_log(format!("[编排错误] {msg}"));
                for idx in 0..requests.len() {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Preflight);
                    rec.error = Some(msg.clone());
                    emit_target(idx, &rec);
                }
                return finish(false, false);
            }
        };
    let deploy_plan =
        match pipeline::resolve_deploy_plan(&target_refs, ctx.enforce_backend_before_frontend) {
            Ok(p) => p,
            Err(msg) => {
                emit_log(format!("[编排错误] {msg}"));
                for idx in 0..requests.len() {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Preflight);
                    rec.error = Some(msg.clone());
                    emit_target(idx, &rec);
                }
                return finish(false, false);
            }
        };
    if !deploy_plan.waves.is_empty() && mode != CicdRunMode::BuildOnly {
        let wave_summary = pipeline::format_plan_waves_summary(&target_refs, &deploy_plan);
        emit_log(format!(
            "=== 发布编排计划（共 {} 波{}）：{wave_summary} ===",
            deploy_plan.waves.len(),
            if ctx.enforce_backend_before_frontend {
                " · 后端优先"
            } else {
                ""
            }
        ));
    }
    for (label, dep_id) in &deploy_plan.ignored_unselected_deps {
        emit_log(format!(
            "[编排提示] 目标「{label}」声明的发布依赖「{dep_id}」未在本次勾选集合中，已忽略该依赖边"
        ));
    }
    for (label, dep_id) in &build_plan.ignored_unselected_deps {
        emit_log(format!(
            "[编排提示] 目标「{label}」声明的构建依赖「{dep_id}」未在本次勾选集合中，已忽略该依赖边"
        ));
    }

    // 构造构建阶段 DAG 调度器（按 build_depends_on 解锁，按 build_plan 优先级出队）。
    let mut build_prio_pos = vec![0usize; requests.len()];
    for (pos, &idx) in build_plan.ordered_indices.iter().enumerate() {
        build_prio_pos[idx] = pos;
    }
    let mut build_id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, req) in requests.iter().enumerate() {
        build_id_to_idx.insert(req.config.id.as_str(), idx);
    }
    let mut build_dependents = vec![Vec::<usize>::new(); requests.len()];
    let mut build_remaining_deps = vec![0usize; requests.len()];
    for (idx, req) in requests.iter().enumerate() {
        let mut seen_dep = BTreeSet::new();
        for raw_dep in &req.config.build_depends_on {
            if let Some(&dep_idx) = build_id_to_idx.get(raw_dep.trim())
                && seen_dep.insert(dep_idx)
            {
                build_dependents[dep_idx].push(idx);
                build_remaining_deps[idx] += 1;
            }
        }
    }
    struct BuildSchedulerState {
        // 0 = 等待依赖/排队, 1 = 执行中, 2 = 成功, 3 = 失败, 4 = 中止或跳过
        status: Vec<u8>,
        prio_pos: Vec<usize>,
        dependents: Vec<Vec<usize>>,
        remaining_deps: Vec<usize>,
    }
    let sched_pair = (
        Mutex::new(BuildSchedulerState {
            status: vec![0u8; requests.len()],
            prio_pos: build_prio_pos,
            dependents: build_dependents,
            remaining_deps: build_remaining_deps,
        }),
        std::sync::Condvar::new(),
    );
    let any_failed = AtomicBool::new(false);
    let any_cancelled = AtomicBool::new(false);
    let fail_abort = Arc::new(AtomicBool::new(false));
    let first_failed_label: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mark_target_failed = |label: &str| {
        any_failed.store(true, Ordering::SeqCst);
        if let Ok(mut first) = first_failed_label.lock()
            && first.is_none()
        {
            *first = Some(label.to_owned());
        }
        if ctx.fail_fast {
            fail_abort.store(true, Ordering::SeqCst);
        }
    };
    let read_first_failed =
        || -> Option<String> { first_failed_label.lock().ok().and_then(|g| g.clone()) };
    let fail_abort_ref = ctx.fail_fast.then_some(&fail_abort);
    type PreflightGuard = Arc<Mutex<BTreeSet<Vec<String>>>>;
    let preflight_guards: Mutex<BTreeMap<PathBuf, PreflightGuard>> = Mutex::new(BTreeMap::new());
    let prepared_slot: Mutex<Vec<PreparedTarget>> = Mutex::new(Vec::new());
    let worker_count = resources.build_jobs.clamp(1, 8).min(requests.len()).max(1);

    let mark_build_done = |idx: usize, succeeded: bool, was_cancelled: bool| {
        let mut dep_skipped = Vec::new();
        if let Ok(mut st) = sched_pair.0.lock() {
            if succeeded {
                st.status[idx] = 2;
                let deps = st.dependents[idx].clone();
                for next in deps {
                    st.remaining_deps[next] = st.remaining_deps[next].saturating_sub(1);
                }
            } else {
                st.status[idx] = if was_cancelled { 4 } else { 3 };
                if !ctx.fail_fast {
                    let mut bfs = VecDeque::from(st.dependents[idx].clone());
                    while let Some(next) = bfs.pop_front() {
                        if st.status[next] == 0 {
                            st.status[next] = 4;
                            dep_skipped.push(next);
                            for downstream in st.dependents[next].clone() {
                                bfs.push_back(downstream);
                            }
                        }
                    }
                }
            }
            sched_pair.1.notify_all();
        }
        if !dep_skipped.is_empty() {
            let reason = format!(
                "因前置构建依赖「{}」未通过已跳过",
                requests[idx].config.label
            );
            for skip_idx in dep_skipped {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(skip_idx).cloned())
                    .unwrap_or_default();
                rec.stage = TargetStage::Skipped;
                rec.error = Some(reason.clone());
                emit_target(skip_idx, &rec);
                emit_log(format!("[{}] {reason}", requests[skip_idx].config.repo_rel));
            }
        }
    };

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let next_item = {
                        let Ok(mut st) = sched_pair.0.lock() else {
                            return;
                        };
                        loop {
                            let aborted = cancel.load(Ordering::Acquire)
                                || (ctx.fail_fast && fail_abort.load(Ordering::Acquire));
                            if aborted {
                                if let Some(idx) = st.status.iter().position(|&s| s == 0) {
                                    st.status[idx] = 4;
                                    sched_pair.1.notify_all();
                                    break Some((idx, true));
                                }
                                break None;
                            }
                            let ready_idx = st
                                .status
                                .iter()
                                .enumerate()
                                .filter(|(i, s)| **s == 0 && st.remaining_deps[*i] == 0)
                                .min_by_key(|(i, _)| st.prio_pos[*i])
                                .map(|(i, _)| i);
                            if let Some(idx) = ready_idx {
                                st.status[idx] = 1;
                                break Some((idx, false));
                            }
                            let has_waiting = st.status.contains(&0);
                            let has_running = st.status.contains(&1);
                            if !has_waiting || !has_running {
                                break None;
                            }
                            st = match sched_pair.1.wait(st) {
                                Ok(guard) => guard,
                                Err(_) => return,
                            };
                        }
                    };
                    let Some((idx, aborted_before_start)) = next_item else {
                        return;
                    };
                    let req = &requests[idx];
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();

                    if aborted_before_start || cancel.load(Ordering::Acquire) {
                        if cancel.load(Ordering::Acquire) {
                            any_cancelled.store(true, Ordering::SeqCst);
                            rec.stage = TargetStage::Cancelled;
                            rec.error = Some("用户中止".into());
                            emit_target(idx, &rec);
                            mark_build_done(idx, false, true);
                        } else {
                            let reason = read_first_failed()
                                .map(|name| format!("因「{name}」失败已跳过（原子构建）"))
                                .unwrap_or_else(|| "因其他目标构建失败已跳过".into());
                            rec.stage = TargetStage::Skipped;
                            rec.error = Some(reason.clone());
                            emit_target(idx, &rec);
                            emit_log(format!("[{}] {reason}", req.config.repo_rel));
                            mark_build_done(idx, false, false);
                        }
                        continue;
                    }

                    let started = Instant::now();
                    let target_log_path = writer
                        .as_ref()
                        .map(|w| w.target_log_path(&req.config.id));
                    rec.build_log_path = target_log_path
                        .as_ref()
                        .map(|p| p.display().to_string());
                    rec.stage = TargetStage::Preflight;
                    emit_target(idx, &rec);

                    let dirty_policy = req.config.effective_dirty_policy(ctx.dirty_branch_policy);
                    let lock_key = match &req.source {
                        CicdSource::DevBranchLatest {
                            checkout_strategy:
                                ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                            ..
                        }
                        | CicdSource::SelectiveReleaseBranch {
                            checkout_strategy:
                                ReleaseCheckoutStrategy::ReusableDeployDir { path, .. },
                            ..
                        } => path.canonicalize().unwrap_or_else(|_| path.clone()),
                        _ => req
                            .repo_root
                            .canonicalize()
                            .unwrap_or_else(|_| req.repo_root.clone()),
                    };

                    let prep_res = (|| -> io::Result<SourcePrepOutput> {
                        let _repo_guard = repo_locks
                            .get(&lock_key)
                            .and_then(|m| m.lock().ok());
                        if is_aborted(&cancel, fail_abort_ref.map(Arc::as_ref)) {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
                        }
                        match &req.source {
                            CicdSource::CurrentCheckout { path, label } => {
                                emit_log(format!(
                                    "[{}] 预检来源 · {label} ({})",
                                    req.config.repo_rel,
                                    path.display()
                                ));
                                let is_primary =
                                    path.canonicalize().ok() == req.repo_root.canonicalize().ok();
                                let will_pull_primary = is_primary
                                    && req
                                        .config
                                        .should_pull_primary(ctx.pull_before_primary_build)
                                    && mode != CicdRunMode::DeployOnly;
                                let (_, _, pre_dirty) = gitspace_git::head_status(path)?;
                                if mode == CicdRunMode::DryRun {
                                    if pre_dirty {
                                        let hint = match dirty_policy {
                                            DirtyBranchPolicy::Fail => {
                                                "预演警告：检测到未提交变更，正式执行将直接构建失败"
                                            }
                                            DirtyBranchPolicy::DiscardAndContinue => {
                                                "预演：检测到未提交变更，正式执行将自动丢弃变更（保留 .gitignore 缓存）并继续"
                                            }
                                            DirtyBranchPolicy::KeepAndBuild => {
                                                if will_pull_primary {
                                                    "预演警告：检测到未提交变更且开启了构建前拉取，正式执行将被拦截"
                                                } else {
                                                    "预演：检测到未提交变更，正式执行将保留当前磁盘改动直接打包"
                                                }
                                            }
                                        };
                                        emit_log(format!("[{}] {hint}", req.config.repo_rel));
                                    }
                                    if will_pull_primary {
                                        let (br, rem, rem_br, is_dirty) =
                                            inspect_primary_pull_target(
                                                path,
                                                &req.config.remote_name,
                                            )?;
                                        emit_log(format!(
                                            "[{}] 预演：构建前将尝试从 {rem}/{rem_br} 快进拉取至主检出分支「{br}」{}",
                                            req.config.repo_rel,
                                            if is_dirty
                                                && dirty_policy
                                                    != DirtyBranchPolicy::DiscardAndContinue
                                            {
                                                "（警告：当前存在未提交变更，正式执行将被拦截）"
                                            } else {
                                                ""
                                            }
                                        ));
                                    }
                                } else if mode != CicdRunMode::DeployOnly {
                                    if pre_dirty {
                                        match dirty_policy {
                                            DirtyBranchPolicy::Fail => {
                                                return Err(io::Error::other(
                                                    "构建分支存在未提交变更，按当前策略已直接构建失败（可先提交/储藏，或在 CI/CD 配置中切换为「丢弃并继续」）",
                                                ));
                                            }
                                            DirtyBranchPolicy::DiscardAndContinue => {
                                                if is_aborted(
                                                    &cancel,
                                                    fail_abort_ref.map(Arc::as_ref),
                                                ) {
                                                    return Err(io::Error::new(
                                                        io::ErrorKind::Interrupted,
                                                        "已中止",
                                                    ));
                                                }
                                                gitspace_git::cicd::discard_worktree_changes(path)?;
                                                emit_log(format!(
                                                    "[{}] 检测到未提交变更，按策略已丢弃工作区变更（保留 .gitignore 依赖缓存）并继续",
                                                    req.config.repo_rel
                                                ));
                                            }
                                            DirtyBranchPolicy::KeepAndBuild => {
                                                if will_pull_primary {
                                                    return Err(io::Error::other(
                                                        "主检出存在未提交变更且开启了「构建前拉取」，当前策略为「保留按磁盘构建」，无法安全快进拉取；请关闭拉取或切换为「丢弃并继续」",
                                                    ));
                                                }
                                                emit_log(format!(
                                                    "[{}] 提示：工作树存在未提交改动，按策略保留当前磁盘内容打包（不清理、不重置）",
                                                    req.config.repo_rel
                                                ));
                                            }
                                        }
                                    }
                                    if will_pull_primary {
                                        emit_log(format!(
                                            "[{}] 构建前拉取主检出远程最新代码…",
                                            req.config.repo_rel
                                        ));
                                        let guard = CombinedCancelGuard::spawn(
                                            Arc::clone(&cancel),
                                            Arc::clone(&fail_abort),
                                        );
                                        let pulled =
                                            gitspace_git::cicd::pull_primary_checkout_with_options(
                                                path,
                                                &req.config.remote_name,
                                                dirty_policy
                                                    == DirtyBranchPolicy::DiscardAndContinue,
                                                Some(guard.flag()),
                                            )?;
                                        drop(guard);
                                        let before_s =
                                            &pulled.before_oid[..pulled.before_oid.len().min(8)];
                                        let after_s =
                                            &pulled.after_oid[..pulled.after_oid.len().min(8)];
                                        if pulled.updated {
                                            emit_log(format!(
                                                "[{}] 已拉取 {}/{} → {before_s} → {after_s}",
                                                req.config.repo_rel,
                                                pulled.remote,
                                                pulled.remote_branch
                                            ));
                                        } else if pulled.ahead_count > 0 {
                                            emit_log(format!(
                                                "[{}] 主检出分支「{}」本地领先远端 {} 笔（已含远端最新提交），无需拉取 ({after_s})",
                                                req.config.repo_rel,
                                                pulled.branch,
                                                pulled.ahead_count
                                            ));
                                        } else {
                                            emit_log(format!(
                                                "[{}] 主检出分支「{}」已是最新 ({after_s})",
                                                req.config.repo_rel, pulled.branch
                                            ));
                                        }
                                    }
                                }
                                let (br, oid, dirty) = gitspace_git::head_status(path)?;
                                rec.branch = br;
                                rec.commit_oid = oid.unwrap_or_default();
                                rec.dirty = dirty;
                                Ok((path.clone(), None, None))
                            }
                            CicdSource::LocalBranch { branch } => {
                                let tmp_dir = ctx.tmp_root.join(&run_id).join(&req.config.id);
                                emit_log(format!(
                                    "[{}] 为本地分支「{branch}」创建隔离构建工作树…",
                                    req.config.repo_rel
                                ));
                                let oid = gitspace_git::add_detached_worktree(
                                    &req.repo_root,
                                    &tmp_dir,
                                    branch,
                                )?;
                                rec.branch = branch.clone();
                                rec.commit_oid = oid;
                                rec.dirty = false;
                                let guard = TempWorktreeGuard {
                                    repo_root: req.repo_root.clone(),
                                    dir: tmp_dir.clone(),
                                };
                                Ok((tmp_dir, Some(guard), None))
                            }
                            CicdSource::DevBranchLatest {
                                remote,
                                branch,
                                fetch_remote,
                                checkout_strategy,
                            } => {
                                let target_repo = match checkout_strategy {
                                    ReleaseCheckoutStrategy::ReusableDeployDir { path, .. } => {
                                        path.as_path()
                                    }
                                    _ => req.repo_root.as_path(),
                                };
                                let dev_oid = if *fetch_remote {
                                    emit_log(format!(
                                        "[{}] 拉取远端分支 {remote}/{branch} 最新提交…",
                                        req.config.repo_rel
                                    ));
                                    {
                                        let guard = fail_abort_ref.map(|fa| {
                                            CombinedCancelGuard::spawn(
                                                Arc::clone(&cancel),
                                                Arc::clone(fa),
                                            )
                                        });
                                        let flag = guard
                                            .as_ref()
                                            .map_or(cancel.as_ref(), CombinedCancelGuard::flag);
                                        gitspace_git::cicd::fetch_remote_branch_with_cancel(
                                            target_repo,
                                            remote,
                                            branch,
                                            Some(flag),
                                        )?
                                    }
                                } else {
                                    resolve_commit_oid(target_repo, branch)?
                                };
                                rec.base_dev_oid = Some(dev_oid.clone());
                                rec.branch = branch.clone();
                                rec.commit_oid = dev_oid.clone();
                                rec.dirty = false;

                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演：开发分支 {branch} -> {}",
                                        req.config.repo_rel,
                                        &dev_oid[..dev_oid.len().min(8)]
                                    ));
                                    return Ok((target_repo.to_path_buf(), None, None));
                                }

                                match checkout_strategy {
                                    ReleaseCheckoutStrategy::ReusableDeployDir {
                                        path,
                                        allow_clean_reset,
                                    } => {
                                        ensure_safe_reusable_dir(
                                            path,
                                            &req.repo_root,
                                            *allow_clean_reset,
                                        )?;
                                        sync_reusable_deploy_dir(
                                            path,
                                            branch,
                                            &dev_oid,
                                            *allow_clean_reset,
                                        )?;
                                        Ok((path.clone(), None, None))
                                    }
                                    ReleaseCheckoutStrategy::IsolatedWorktree {
                                        keep_worktree,
                                    } => {
                                        let tmp_dir =
                                            ctx.tmp_root.join(&run_id).join(&req.config.id);
                                        add_detached_worktree_at_oid(
                                            &req.repo_root,
                                            &tmp_dir,
                                            &dev_oid,
                                        )?;
                                        let guard = (!keep_worktree).then(|| TempWorktreeGuard {
                                            repo_root: req.repo_root.clone(),
                                            dir: tmp_dir.clone(),
                                        });
                                        Ok((tmp_dir, guard, None))
                                    }
                                    ReleaseCheckoutStrategy::InPlaceCheckout => {
                                        if dirty_policy == DirtyBranchPolicy::DiscardAndContinue {
                                            if is_aborted(
                                                &cancel,
                                                fail_abort_ref.map(Arc::as_ref),
                                            ) {
                                                return Err(io::Error::new(
                                                    io::ErrorKind::Interrupted,
                                                    "已中止",
                                                ));
                                            }
                                            let (_, _, dirty) =
                                                gitspace_git::head_status(&req.repo_root)?;
                                            if dirty {
                                                gitspace_git::cicd::discard_worktree_changes(
                                                    &req.repo_root,
                                                )?;
                                                emit_log(format!(
                                                    "[{}] 原地检出前按策略已丢弃工作区变更（保留 .gitignore 依赖缓存）",
                                                    req.config.repo_rel
                                                ));
                                            }
                                        }
                                        let head = sync_reusable_deploy_dir(
                                            &req.repo_root,
                                            branch,
                                            &dev_oid,
                                            false,
                                        )?;
                                        rec.commit_oid = head;
                                        Ok((req.repo_root.clone(), None, None))
                                    }
                                }
                            }
                            CicdSource::SelectiveReleaseBranch {
                                remote,
                                dev_branch,
                                fetch_remote,
                                new_branch,
                                dropped_oids,
                                keep_branch,
                                checkout_strategy,
                            } => {
                                let target_repo = match checkout_strategy {
                                    ReleaseCheckoutStrategy::ReusableDeployDir { path, .. } => {
                                        path.as_path()
                                    }
                                    _ => req.repo_root.as_path(),
                                };
                                let dev_oid = if *fetch_remote {
                                    emit_log(format!(
                                        "[{}] 拉取基准开发分支 {remote}/{dev_branch}…",
                                        req.config.repo_rel
                                    ));
                                    {
                                        let guard = fail_abort_ref.map(|fa| {
                                            CombinedCancelGuard::spawn(
                                                Arc::clone(&cancel),
                                                Arc::clone(fa),
                                            )
                                        });
                                        let flag = guard
                                            .as_ref()
                                            .map_or(cancel.as_ref(), CombinedCancelGuard::flag);
                                        gitspace_git::cicd::fetch_remote_branch_with_cancel(
                                            target_repo,
                                            remote,
                                            dev_branch,
                                            Some(flag),
                                        )?
                                    }
                                } else {
                                    resolve_commit_oid(target_repo, dev_branch)?
                                };
                                rec.base_dev_oid = Some(dev_oid.clone());
                                rec.release_branch = Some(new_branch.clone());
                                rec.dropped_commits = dropped_oids.clone();

                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演：将基于 {dev_branch} ({}) 新建发布分支 {new_branch}（剔除 {} 笔）",
                                        req.config.repo_rel,
                                        &dev_oid[..dev_oid.len().min(8)],
                                        dropped_oids.len()
                                    ));
                                    rec.branch = new_branch.clone();
                                    rec.commit_oid = dev_oid;
                                    return Ok((target_repo.to_path_buf(), None, None));
                                }

                                if matches!(
                                    checkout_strategy,
                                    ReleaseCheckoutStrategy::InPlaceCheckout
                                ) && dirty_policy == DirtyBranchPolicy::DiscardAndContinue
                                {
                                    if is_aborted(&cancel, fail_abort_ref.map(Arc::as_ref)) {
                                        return Err(io::Error::new(
                                            io::ErrorKind::Interrupted,
                                            "已中止",
                                        ));
                                    }
                                    let (_, _, dirty) = gitspace_git::head_status(&req.repo_root)?;
                                    if dirty {
                                        gitspace_git::cicd::discard_worktree_changes(
                                            &req.repo_root,
                                        )?;
                                        emit_log(format!(
                                            "[{}] 原地创建发布分支前按策略已丢弃工作区变更（保留 .gitignore 依赖缓存）",
                                            req.config.repo_rel
                                        ));
                                    }
                                }
                                let recent = list_recent_commits(target_repo, &dev_oid, 200)?;
                                let tmp_dir = ctx.tmp_root.join(&run_id).join(&req.config.id);
                                let git_mode = to_git_checkout_mode(
                                    checkout_strategy,
                                    &req.repo_root,
                                    &tmp_dir,
                                )?;
                                let drop_set: BTreeSet<String> =
                                    dropped_oids.iter().cloned().collect();
                                emit_log(format!(
                                    "[{}] 组装发布分支 {new_branch}（剔除 {} 笔，策略：{}）…",
                                    req.config.repo_rel,
                                    drop_set.len(),
                                    checkout_strategy.label()
                                ));
                                match assemble_selective_release_branch(
                                    &req.repo_root,
                                    &git_mode,
                                    &dev_oid,
                                    &recent,
                                    &drop_set,
                                    new_branch,
                                    true,
                                )? {
                                    ReleaseBranchOutcome::Ready {
                                        branch,
                                        oid,
                                        work_dir,
                                        picked_oids,
                                        dropped_oids,
                                        ..
                                    } => {
                                        rec.branch = branch.clone();
                                        rec.commit_oid = oid;
                                        rec.included_commits = picked_oids;
                                        rec.dropped_commits = dropped_oids;
                                        let guard = match checkout_strategy {
                                            ReleaseCheckoutStrategy::IsolatedWorktree {
                                                keep_worktree: false,
                                            } => Some(TempWorktreeGuard {
                                                repo_root: req.repo_root.clone(),
                                                dir: work_dir.clone(),
                                            }),
                                            _ => None,
                                        };
                                        let cleanup_branch = (!keep_branch)
                                            .then(|| (target_repo.to_path_buf(), branch));
                                        Ok((work_dir, guard, cleanup_branch))
                                    }
                                    ReleaseBranchOutcome::Conflict(cf) => Err(io::Error::other(
                                        format!(
                                            "挑提交冲突：{}（{}），冲突文件：{}",
                                            &cf.commit_oid[..cf.commit_oid.len().min(8)],
                                            cf.subject,
                                            cf.conflict_files.join(", ")
                                        ),
                                    )),
                                }
                            }
                        }
                    })();

                    let (work_dir, tmp_guard, cleanup_branch) = match prep_res {
                        Ok(tuple) => tuple,
                        Err(e) => {
                            let msg = e.to_string();
                            let is_int = e.kind() == io::ErrorKind::Interrupted;
                            if is_int {
                                rec.stage = TargetStage::Cancelled;
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                    rec.error = Some("用户中止".into());
                                } else {
                                    let reason = read_first_failed()
                                        .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                        .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                    rec.error = Some(reason);
                                }
                            } else {
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Preflight);
                                rec.error = Some(msg.clone());
                                mark_target_failed(&req.config.label);
                            }
                            rec.elapsed_ms = started.elapsed().as_millis() as u64;
                            emit_target(idx, &rec);
                            emit_log(format!(
                                "[{}] {}",
                                req.config.repo_rel,
                                if is_int {
                                    rec.error.clone().unwrap_or_else(|| "已中止".into())
                                } else {
                                    format!("源准备失败：{msg}")
                                }
                            ));
                            mark_build_done(idx, false, is_int);
                            continue;
                        }
                    };

                    // Stage 3: 构建打包（支持纯 Rust 内容指纹缓存；DeployOnly 模式跳过构建）
                    let is_deploy_only = mode == CicdRunMode::DeployOnly;
                    let cache_active = req.config.use_build_cache
                        && mode != CicdRunMode::DryRun
                        && !is_deploy_only;
                    let cache_dir = ctx.cache_root.join(&req.config.id);
                    let mut cache_key: Option<String> = None;
                    let mut restored_artifact: Option<PathBuf> = None;

                    if cache_active
                        && !req.config.build_cmd.is_empty()
                        && let Ok(key) = compute_build_cache_key(
                            &work_dir,
                            &req.config.id,
                            &req.config.pre_build_cmd,
                            &req.config.build_cmd,
                            &req.config.artifact_path,
                        )
                    {
                        let ext = if req.config.package_as_zip {
                            "zip"
                        } else {
                            Path::new(&req.config.artifact_path)
                                .extension()
                                .and_then(|s| s.to_str())
                                .filter(|s| !s.is_empty() && !s.contains('*'))
                                .unwrap_or("bin")
                        };
                        let dst = run_artifact_dir
                            .join(&req.config.id)
                            .join(format!("cached.{ext}"));
                        if restore_cached_artifact(&cache_dir, &key, &dst) {
                            rec.cache_hit = true;
                            restored_artifact = Some(dst);
                            emit_log(format!(
                                "[{}] 命中构建指纹缓存，跳过编译",
                                req.config.repo_rel
                            ));
                        } else {
                            cache_key = Some(key);
                        }
                    }

                    if mode != CicdRunMode::DryRun
                        && !is_deploy_only
                        && !req.config.build_cmd.is_empty()
                        && restored_artifact.is_none()
                    {
                        rec.stage = TargetStage::Building;
                        emit_target(idx, &rec);
                        let effective_workers = req
                            .config
                            .workers_override
                            .unwrap_or(resources.build_workers)
                            .clamp(1, 8);
                        let preflight_steps = resolve_js_preflight_commands(
                            &work_dir,
                            &req.config.build_cmd,
                            &req.config.pre_build_cmd,
                            effective_workers,
                        );
                        let mut preflight_err: Option<io::Error> = None;
                        if !preflight_steps.is_empty() {
                            let canon_dir = work_dir
                                .canonicalize()
                                .unwrap_or_else(|_| work_dir.clone());
                            let dir_guard_arc = preflight_guards
                                .lock()
                                .ok()
                                .map(|mut map| {
                                    Arc::clone(
                                        map.entry(canon_dir)
                                            .or_insert_with(|| Arc::new(Mutex::new(BTreeSet::new()))),
                                    )
                                });
                            if let Some(dir_arc) = dir_guard_arc
                                && let Ok(mut completed_steps) = dir_arc.lock()
                            {
                                for (step_label, step_argv) in preflight_steps {
                                    if completed_steps.contains(&step_argv) {
                                        emit_log(format!(
                                            "[{}] 复用已完成前置步骤 · {step_label}",
                                            req.config.repo_rel
                                        ));
                                        continue;
                                    }
                                    emit_log(format!(
                                        "[{}] {step_label} · {}",
                                        req.config.repo_rel,
                                        step_argv.join(" ")
                                    ));
                                    if let Err(e) = run_streaming_cmd(
                                        &step_argv,
                                        &work_dir,
                                        &resources,
                                        Some(&req.config),
                                        &ctx.toolchain,
                                        &extra_tool_bins,
                                        target_log_path.as_deref(),
                                        true,
                                        &active_scrubber,
                                        &cancel,
                                        fail_abort_ref,
                                        &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                                    ) {
                                        preflight_err = Some(e);
                                        break;
                                    }
                                    completed_steps.insert(step_argv);
                                }
                            }
                        }
                        if let Some(e) = preflight_err {
                            let is_int = e.kind() == io::ErrorKind::Interrupted;
                            if is_int {
                                rec.stage = TargetStage::Cancelled;
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                    rec.error = Some("用户中止".into());
                                } else {
                                    let reason = read_first_failed()
                                        .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                        .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                    rec.error = Some(reason);
                                }
                            } else {
                                mark_target_failed(&req.config.label);
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Building);
                                rec.error = Some(e.to_string());
                            }
                            rec.elapsed_ms = started.elapsed().as_millis() as u64;
                            emit_target(idx, &rec);
                            emit_log(format!(
                                "[{}] {}",
                                req.config.repo_rel,
                                if is_int {
                                    rec.error.clone().unwrap_or_else(|| "已中止".into())
                                } else {
                                    format!("前置构建未通过 · {e}")
                                }
                            ));
                            cleanup_prepared(vec![PreparedTarget {
                                idx,
                                work_dir,
                                artifact: None,
                                extra_artifact: None,
                                tmp_guard,
                                cleanup_branch,
                            }]);
                            mark_build_done(idx, false, is_int);
                            continue;
                        }
                        emit_log(format!(
                            "[{}] 执行构建 · {}",
                            req.config.repo_rel,
                            req.config.build_cmd.join(" ")
                        ));
                        if let Err(e) = run_streaming_cmd(
                            &req.config.build_cmd,
                            &work_dir,
                            &resources,
                            Some(&req.config),
                            &ctx.toolchain,
                            &extra_tool_bins,
                            target_log_path.as_deref(),
                            true,
                            &active_scrubber,
                            &cancel,
                            fail_abort_ref,
                            &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                        ) {
                            let is_int = e.kind() == io::ErrorKind::Interrupted;
                            if is_int {
                                rec.stage = TargetStage::Cancelled;
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                    rec.error = Some("用户中止".into());
                                } else {
                                    let reason = read_first_failed()
                                        .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                        .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                    rec.error = Some(reason);
                                }
                            } else {
                                mark_target_failed(&req.config.label);
                                rec.stage = TargetStage::Failed;
                                rec.failed_stage = Some(TargetStage::Building);
                                rec.error = Some(e.to_string());
                            }
                            rec.elapsed_ms = started.elapsed().as_millis() as u64;
                            emit_target(idx, &rec);
                            emit_log(format!(
                                "[{}] {}",
                                req.config.repo_rel,
                                if is_int {
                                    rec.error.clone().unwrap_or_else(|| "已中止".into())
                                } else {
                                    format!("构建未通过 · {e}")
                                }
                            ));
                            cleanup_prepared(vec![PreparedTarget {
                                idx,
                                work_dir,
                                artifact: None,
                                extra_artifact: None,
                                tmp_guard,
                                cleanup_branch,
                            }]);
                            mark_build_done(idx, false, is_int);
                            continue;
                        }
                        if req.include_extra && !req.config.extra_build_cmd.is_empty() {
                            emit_log(format!(
                                "[{}] 执行附属构建 · {}",
                                req.config.repo_rel,
                                req.config.extra_build_cmd.join(" ")
                            ));
                            if let Err(e) = run_streaming_cmd(
                                &req.config.extra_build_cmd,
                                &work_dir,
                                &resources,
                                Some(&req.config),
                                &ctx.toolchain,
                                &extra_tool_bins,
                                target_log_path.as_deref(),
                                true,
                                &active_scrubber,
                                &cancel,
                                fail_abort_ref,
                                &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                            ) {
                                let is_int = e.kind() == io::ErrorKind::Interrupted;
                                if is_int {
                                    rec.stage = TargetStage::Cancelled;
                                    if cancel.load(Ordering::Acquire) {
                                        any_cancelled.store(true, Ordering::SeqCst);
                                        rec.error = Some("用户中止".into());
                                    } else {
                                        let reason = read_first_failed()
                                            .map(|n| format!("因「{n}」失败已自动中止（原子构建）"))
                                            .unwrap_or_else(|| "因其他目标失败已自动中止".into());
                                        rec.error = Some(reason);
                                    }
                                } else {
                                    mark_target_failed(&req.config.label);
                                    rec.stage = TargetStage::Failed;
                                    rec.failed_stage = Some(TargetStage::Building);
                                    rec.error = Some(e.to_string());
                                }
                                rec.elapsed_ms = started.elapsed().as_millis() as u64;
                                emit_target(idx, &rec);
                                emit_log(format!(
                                    "[{}] {}",
                                    req.config.repo_rel,
                                    if is_int {
                                        rec.error.clone().unwrap_or_else(|| "已中止".into())
                                    } else {
                                        format!("附属构建未通过 · {e}")
                                    }
                                ));
                                cleanup_prepared(vec![PreparedTarget {
                                    idx,
                                    work_dir,
                                    artifact: None,
                                    extra_artifact: None,
                                    tmp_guard,
                                    cleanup_branch,
                                }]);
                                mark_build_done(idx, false, is_int);
                                continue;
                            }
                        }
                    }

                    // Stage 4: 制品解析、目录打包、权限规范化、软链与内容校验
                    rec.stage = TargetStage::Verifying;
                    emit_target(idx, &rec);
                    let mut main_art = None;
                    let mut extra_art = None;
                    if req.explicit_artifact.is_some() || !req.config.artifact_path.trim().is_empty() {
                        let verify_res = if let Some(explicit) = req.explicit_artifact.clone() {
                            verify_and_prepare_artifact(
                                &explicit,
                                None,
                                req.config.verify_archive,
                                req.config.forbid_symlinks,
                                req.config.verify_required_entry.as_deref(),
                                req.config.verify_entry_pattern.as_deref(),
                            )
                        } else if let Some(cached) = restored_artifact.clone() {
                            verify_and_prepare_artifact(
                                &cached,
                                None,
                                req.config.verify_archive,
                                req.config.forbid_symlinks,
                                req.config.verify_required_entry.as_deref(),
                                req.config.verify_entry_pattern.as_deref(),
                            )
                        } else {
                            let zip_dest = (req.config.package_as_zip
                                && !matches!(mode, CicdRunMode::DryRun | CicdRunMode::DeployOnly))
                            .then(|| {
                                run_artifact_dir
                                    .join(&req.config.id)
                                    .join("dist.zip")
                            });
                            resolve_artifact(&work_dir, &req.config.artifact_path).and_then(|p| {
                                verify_and_prepare_artifact(
                                    &p,
                                    zip_dest.as_deref(),
                                    req.config.verify_archive,
                                    req.config.forbid_symlinks,
                                    req.config.verify_required_entry.as_deref(),
                                    req.config.verify_entry_pattern.as_deref(),
                                )
                            })
                        };

                        match verify_res {
                            Ok(ver) => {
                                rec.artifact_resolved = Some(ver.path.display().to_string());
                                rec.artifact_bytes = Some(ver.bytes);
                                rec.artifact_sha256 = ver.sha256.clone();
                                emit_log(format!(
                                    "[{}] 制品校验通过 · {} ({})",
                                    req.config.repo_rel,
                                    ver.path.display(),
                                    format_bytes(ver.bytes)
                                ));
                                // 构后双检输入指纹一致才写入缓存，避免编译期间改文件污染缓存。
                                if let Some(ref key) = cache_key
                                    && let Ok(after_key) = compute_build_cache_key(
                                        &work_dir,
                                        &req.config.id,
                                        &req.config.pre_build_cmd,
                                        &req.config.build_cmd,
                                        &req.config.artifact_path,
                                    )
                                {
                                    if &after_key == key {
                                        let _ = store_cached_artifact(&cache_dir, key, &ver.path);
                                    } else {
                                        emit_log(format!(
                                            "[{}] 构建期间输入发生变化，跳过缓存保存",
                                            req.config.repo_rel
                                        ));
                                    }
                                }
                                main_art = Some(ver.path);
                            }
                            Err(e) => {
                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演提示：{e}（正式构建后将重新生成并校验）",
                                        req.config.repo_rel
                                    ));
                                } else {
                                    rec.stage = TargetStage::Failed;
                                    rec.failed_stage = Some(TargetStage::Verifying);
                                    rec.error = Some(e.to_string());
                                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                                    emit_target(idx, &rec);
                                    emit_log(format!("[{}] 制品校验失败 · {e}", req.config.repo_rel));
                                    mark_target_failed(&req.config.label);
                                    cleanup_prepared(vec![PreparedTarget {
                                        idx,
                                        work_dir,
                                        artifact: None,
                                        extra_artifact: None,
                                        tmp_guard,
                                        cleanup_branch,
                                    }]);
                                    mark_build_done(idx, false, false);
                                    continue;
                                }
                            }
                        }
                    }

                    if req.include_extra && !req.config.extra_artifact_path.trim().is_empty() {
                        match resolve_artifact(&work_dir, &req.config.extra_artifact_path) {
                            Ok(p) => {
                                rec.extra_artifact_resolved = Some(p.display().to_string());
                                extra_art = Some(p);
                            }
                            Err(e) => {
                                if mode == CicdRunMode::DryRun {
                                    emit_log(format!(
                                        "[{}] 预演提示：附属产物 · {e}",
                                        req.config.repo_rel
                                    ));
                                } else {
                                    rec.stage = TargetStage::Failed;
                                    rec.failed_stage = Some(TargetStage::Verifying);
                                    rec.error = Some(format!("附属产物校验失败 · {e}"));
                                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                                    emit_target(idx, &rec);
                                    mark_target_failed(&req.config.label);
                                    cleanup_prepared(vec![PreparedTarget {
                                        idx,
                                        work_dir,
                                        artifact: None,
                                        extra_artifact: None,
                                        tmp_guard,
                                        cleanup_branch,
                                    }]);
                                    mark_build_done(idx, false, false);
                                    continue;
                                }
                            }
                        }
                    }

                    rec.elapsed_ms = started.elapsed().as_millis() as u64;
                    if mode == CicdRunMode::BuildOnly {
                        rec.stage = TargetStage::Passed;
                        if let Some(ref w) = writer {
                            w.write_meta(&DeployMetaLine {
                                env: env.id.clone(),
                                mode: mode.key().into(),
                                target: rec.id.clone(),
                                repo: rec.repo_rel.clone(),
                                branch: rec.branch.clone(),
                                commit: rec.commit_oid.clone(),
                                base_oid: rec.base_dev_oid.clone(),
                                release_branch: rec.release_branch.clone(),
                                included: rec.included_commits.clone(),
                                dropped: rec.dropped_commits.clone(),
                                passed: true,
                            });
                        }
                    }
                    emit_target(idx, &rec);

                    if let Ok(mut list) = prepared_slot.lock() {
                        list.push(PreparedTarget {
                            idx,
                            work_dir,
                            artifact: main_art,
                            extra_artifact: extra_art,
                            tmp_guard,
                            cleanup_branch,
                        });
                    }
                    mark_build_done(idx, true, false);
                }
            });
        }
    });

    let mut prepared = prepared_slot.into_inner().unwrap_or_default();
    let mut deploy_pos = vec![usize::MAX; requests.len()];
    for (pos, &idx) in deploy_plan.ordered_indices.iter().enumerate() {
        deploy_pos[idx] = pos;
    }
    prepared.sort_by_key(|p| (deploy_pos[p.idx], p.idx));
    let build_all_ok = !any_failed.load(Ordering::Relaxed);
    let mut cancelled = any_cancelled.load(Ordering::Relaxed);

    if mode == CicdRunMode::BuildOnly {
        cleanup_prepared(prepared);
        let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
        let passed = build_all_ok && !cancelled;
        emit_log(format!(
            "=== 构建阶段结束 · {} ===",
            if passed {
                "全部通过"
            } else if cancelled {
                "已中止"
            } else {
                "存在失败目标"
            }
        ));
        return finish(passed, cancelled);
    }

    // 全构建闸门：任一目标构建/校验失败或中止时，不进入任何目标的上传与发布阶段。
    if (!build_all_ok || cancelled)
        && matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly)
    {
        let failed_names: Vec<String> = records
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|r| r.stage == TargetStage::Failed)
                    .map(|r| r.label.clone())
                    .collect()
            })
            .unwrap_or_default();
        let msg = if cancelled {
            "用户中止，已取消发布阶段".to_owned()
        } else if failed_names.is_empty() {
            "存在构建或校验失败目标，已拦截全部发布（可点击「重试失败」）".to_owned()
        } else if mode == CicdRunMode::DeployOnly {
            format!(
                "制品校验已通过，因「{}」失败，发布闸门已拦截本次发布",
                failed_names.join("、")
            )
        } else {
            format!(
                "构建已通过，因「{}」失败，发布闸门已拦截本次发布",
                failed_names.join("、")
            )
        };
        emit_log(format!("[闸门] {msg}"));
        for p in &prepared {
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(p.idx).cloned())
                .unwrap_or_default();
            rec.stage = TargetStage::Skipped;
            rec.error = Some(msg.clone());
            emit_target(p.idx, &rec);
        }
        cleanup_prepared(prepared);
        let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
        return finish(false, cancelled);
    }

    // Stage 5: 原生服务器 CD（并发上传 → 全上传闸门 → 串行远端部署 + 健康探针）或兼容旧发布脚本
    let mut deploy_all_ok = build_all_ok;
    let is_dry = mode == CicdRunMode::DryRun;

    if let Some(ref server) = env.server
        && !is_dry
    {
        let staging_guard = RemoteStagingGuard::new(
            server.clone(),
            env_creds.clone(),
            ctx.cd_tools.clone(),
            Arc::clone(&active_scrubber),
            server.keep_uploaded_artifact,
        );
        let mut upload_items: Vec<UploadItem> = Vec::new();
        for p in &prepared {
            let req = &requests[p.idx];
            if !req.config.deploy_cmd_override.is_empty() {
                continue;
            }
            let Some(ref local_art) = p.artifact else {
                continue;
            };
            let ext = local_art
                .extension()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| format!(".{s}"))
                .unwrap_or_default();
            let safe_tid: String = req
                .config
                .id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let upload_root = server.remote_upload_dir.trim().trim_end_matches('/');
            let upload_root = if upload_root.is_empty() {
                "/"
            } else {
                upload_root
            };
            let remote_staged = format!(
                "{}/gitspace-{}-{}-{}{ext}",
                if upload_root == "/" { "" } else { upload_root },
                env.id,
                run_id,
                safe_tid
            );
            let upload_log_path = writer.as_ref().map(|w| w.upload_log_path(&req.config.id));
            upload_items.push(UploadItem {
                idx: p.idx,
                target_id: req.config.id.clone(),
                repo_rel: req.config.repo_rel.clone(),
                local_artifact: local_art.clone(),
                remote_staged_path: remote_staged,
                upload_log_path,
            });
        }

        let (upload_ok, upload_cancelled, staged_map) = if upload_items.is_empty() {
            (true, false, BTreeMap::new())
        } else {
            emit_log(format!(
                "=== 开始并发上传 · 目标 {} 个 · 上传并发 {} ===",
                upload_items.len(),
                resources.upload_jobs.clamp(1, 6)
            ));
            cd::upload_artifacts_parallel_with_policy(
                &upload_items,
                resources.upload_jobs,
                resources.background_nice,
                ctx.fail_fast,
                server,
                &env_creds,
                &ctx.cd_tools,
                &active_scrubber,
                &staging_guard,
                &cancel,
                &|idx, staged| {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.stage = TargetStage::Uploading;
                    rec.remote_staged_path = Some(staged.to_owned());
                    rec.upload_log_path = writer
                        .as_ref()
                        .map(|w| w.upload_log_path(&rec.id).display().to_string());
                    emit_target(idx, &rec);
                },
                &|idx, res, elapsed| {
                    let mut rec = records
                        .lock()
                        .ok()
                        .and_then(|l| l.get(idx).cloned())
                        .unwrap_or_default();
                    rec.elapsed_ms += elapsed;
                    match res {
                        Ok(staged) => {
                            rec.stage = TargetStage::Uploaded;
                            rec.remote_staged_path = Some(staged);
                            emit_log(format!("[{}] 上传完成，等待按序部署", rec.repo_rel));
                        }
                        Err(msg) => {
                            rec.stage = if msg.contains("中止") {
                                TargetStage::Cancelled
                            } else if msg.contains("跳过") {
                                TargetStage::Skipped
                            } else {
                                rec.failed_stage = Some(TargetStage::Uploading);
                                TargetStage::Failed
                            };
                            rec.error = Some(msg.clone());
                            emit_log(format!("[{}] 上传未通过 · {msg}", rec.repo_rel));
                        }
                    }
                    emit_target(idx, &rec);
                },
                &|line| emit_log(line),
            )
        };

        if upload_cancelled {
            cancelled = true;
        }
        // 全上传闸门：任一上传失败或取消时，清理远端暂存并阻断全部远端部署。
        if !upload_ok || upload_cancelled {
            let msg = if upload_cancelled {
                "用户中止，已清理远端暂存并取消全部发布"
            } else {
                "存在上传失败目标，已清理远端暂存并阻断全部远端部署"
            };
            emit_log(format!("[上传闸门] {msg}"));
            for p in &prepared {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                if matches!(
                    rec.stage,
                    TargetStage::Uploading | TargetStage::Uploaded | TargetStage::Verifying
                ) {
                    rec.stage = TargetStage::Skipped;
                    rec.error = Some(msg.into());
                    emit_target(p.idx, &rec);
                }
            }
            staging_guard.cleanup_now();
            cleanup_prepared(prepared);
            let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
            return finish(false, cancelled);
        }

        // Stage 5b: 按发布拓扑编排顺序串行远端部署与健康检查
        let deploy_seq_labels: Vec<String> = prepared
            .iter()
            .map(|p| {
                let req = &requests[p.idx];
                format!(
                    "{}({})",
                    req.config.label,
                    pipeline::effective_deploy_stage(&req.config).short_label()
                )
            })
            .collect();
        if !deploy_seq_labels.is_empty() {
            emit_log(format!(
                "=== 开始按编排顺序串行远端部署：{} ===",
                deploy_seq_labels.join(" → ")
            ));
        }
        let mut deployed_labels: Vec<String> = Vec::new();
        let mut aborted_reason: Option<(bool, String)> = None;
        for p in &prepared {
            let idx = p.idx;
            let req = &requests[idx];
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                rec.stage = TargetStage::Cancelled;
                rec.error = Some("用户中止".into());
                emit_target(idx, &rec);
                aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                break;
            }
            if !req.config.deploy_cmd_override.is_empty() {
                // 单仓自定义本地发布脚本覆写
                let art_str = p
                    .artifact
                    .as_ref()
                    .map(|a| a.display().to_string())
                    .unwrap_or_else(|| req.config.artifact_path.clone());
                let extra_str = p
                    .extra_artifact
                    .as_ref()
                    .map(|a| a.display().to_string())
                    .unwrap_or_default();
                let argv = expand_deploy_args(
                    &req.config.deploy_cmd_override,
                    &env.id,
                    &req.config.deploy_target_key,
                    &art_str,
                    &extra_str,
                    &p.work_dir.display().to_string(),
                    &rec.branch,
                    &rec.commit_oid,
                    false,
                );
                rec.stage = TargetStage::Deploying;
                emit_target(idx, &rec);
                let started = Instant::now();
                let cd_log = writer.as_ref().map(|w| w.cd_log_path(&req.config.id));
                rec.cd_log_path = cd_log.as_ref().map(|d| d.display().to_string());
                match run_streaming_cmd(
                    &argv,
                    &p.work_dir,
                    &resources,
                    Some(&req.config),
                    &ctx.toolchain,
                    &extra_tool_bins,
                    cd_log.as_deref(),
                    false,
                    &active_scrubber,
                    &cancel,
                    None,
                    &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                ) {
                    Ok(()) => {
                        rec.stage = TargetStage::Passed;
                        rec.cd_exit_code = Some(0);
                        rec.elapsed_ms += started.elapsed().as_millis() as u64;
                        deployed_labels.push(rec.label.clone());
                        if let Some(ref w) = writer {
                            w.write_meta(&DeployMetaLine {
                                env: env.id.clone(),
                                mode: mode.key().into(),
                                target: rec.id.clone(),
                                repo: rec.repo_rel.clone(),
                                branch: rec.branch.clone(),
                                commit: rec.commit_oid.clone(),
                                base_oid: rec.base_dev_oid.clone(),
                                release_branch: rec.release_branch.clone(),
                                included: rec.included_commits.clone(),
                                dropped: rec.dropped_commits.clone(),
                                passed: true,
                            });
                        }
                        emit_target(idx, &rec);
                    }
                    Err(e) => {
                        if e.kind() == io::ErrorKind::Interrupted {
                            cancelled = true;
                            rec.stage = TargetStage::Cancelled;
                            aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                        } else {
                            deploy_all_ok = false;
                            rec.stage = TargetStage::Failed;
                            rec.failed_stage = Some(TargetStage::Deploying);
                            aborted_reason = Some((
                                false,
                                format!(
                                    "因前置目标「{}」发布失败已阻断后续部署，已清理远端暂存",
                                    req.config.label
                                ),
                            ));
                        }
                        rec.error = Some(e.to_string());
                        rec.elapsed_ms += started.elapsed().as_millis() as u64;
                        emit_target(idx, &rec);
                        break;
                    }
                }
                continue;
            }
            let Some(staged_path) = staged_map.get(&idx) else {
                emit_log(format!(
                    "[{}] 跳过远端发布（无待上传产物）",
                    req.config.repo_rel
                ));
                rec.stage = TargetStage::Skipped;
                rec.error = Some("未找到可上传产物".into());
                deploy_all_ok = false;
                emit_target(idx, &rec);
                continue;
            };
            let cd_log = writer.as_ref().map(|w| w.cd_log_path(&req.config.id));
            rec.cd_log_path = cd_log.as_ref().map(|d| d.display().to_string());
            rec.stage = TargetStage::Deploying;
            emit_target(idx, &rec);
            emit_log(format!(
                "[{}] 执行远端 CD 部署（串行）…",
                req.config.repo_rel
            ));
            let started = Instant::now();
            match deploy_remote_target_with_tail(
                server,
                &env_creds,
                &ctx.cd_tools,
                &active_scrubber,
                &env.id,
                &req.config.deploy_target_key,
                staged_path,
                req.config.remote_dest_path.as_deref(),
                req.config.remote_script_override.as_deref(),
                &req.config.remote_script_args_override,
                &rec.branch,
                &rec.commit_oid,
                cd_log.as_deref(),
                &cancel,
                &|line| emit_log(format!("[{}][CD] {line}", req.config.repo_rel)),
            ) {
                Ok((0, _)) => {
                    rec.cd_exit_code = Some(0);
                    let health_url = req
                        .config
                        .post_deploy_health_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            server
                                .health_check_url
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        });
                    if let Some(url) = health_url
                        && let Err(he) = wait_for_http_health(
                            url,
                            server.health_timeout_secs,
                            &ctx.cd_tools,
                            &cancel,
                            &|line| emit_log(format!("[{}][健康检查] {line}", req.config.repo_rel)),
                        )
                    {
                        if he.kind() == io::ErrorKind::Interrupted {
                            cancelled = true;
                            rec.stage = TargetStage::Cancelled;
                            aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                        } else {
                            deploy_all_ok = false;
                            rec.stage = TargetStage::Failed;
                            rec.failed_stage = Some(TargetStage::Deploying);
                            aborted_reason = Some((
                                false,
                                format!(
                                    "因前置目标「{}」健康检查失败已阻断后续部署，已清理远端暂存",
                                    req.config.label
                                ),
                            ));
                        }
                        rec.error = Some(he.to_string());
                        rec.elapsed_ms += started.elapsed().as_millis() as u64;
                        emit_target(idx, &rec);
                        break;
                    }
                    rec.stage = TargetStage::Passed;
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    deployed_labels.push(rec.label.clone());
                    if let Some(ref w) = writer {
                        w.write_meta(&DeployMetaLine {
                            env: env.id.clone(),
                            mode: mode.key().into(),
                            target: rec.id.clone(),
                            repo: rec.repo_rel.clone(),
                            branch: rec.branch.clone(),
                            commit: rec.commit_oid.clone(),
                            base_oid: rec.base_dev_oid.clone(),
                            release_branch: rec.release_branch.clone(),
                            included: rec.included_commits.clone(),
                            dropped: rec.dropped_commits.clone(),
                            passed: true,
                        });
                    }
                    emit_target(idx, &rec);
                }
                Ok((code, tail)) => {
                    deploy_all_ok = false;
                    rec.cd_exit_code = Some(code);
                    rec.stage = TargetStage::Failed;
                    rec.failed_stage = Some(TargetStage::Deploying);
                    let diag = describe_remote_failure("远端 CD 部署", code, &tail);
                    rec.error = Some(diag.clone());
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    emit_target(idx, &rec);
                    emit_log(format!("[{}] {diag}，已停止后续目标", req.config.repo_rel));
                    aborted_reason = Some((
                        false,
                        format!(
                            "因前置目标「{}」发布失败已阻断后续部署，已清理远端暂存",
                            req.config.label
                        ),
                    ));
                    break;
                }
                Err(e) => {
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    if is_int {
                        cancelled = true;
                        rec.stage = TargetStage::Cancelled;
                        aborted_reason = Some((true, "用户中止，已取消后续目标部署".into()));
                    } else {
                        deploy_all_ok = false;
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Deploying);
                        aborted_reason = Some((
                            false,
                            format!(
                                "因前置目标「{}」发布失败已阻断后续部署，已清理远端暂存",
                                req.config.label
                            ),
                        ));
                    }
                    rec.error = Some(e.to_string());
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    emit_target(idx, &rec);
                    break;
                }
            }
        }
        if let Some((is_cancel_abort, reason)) = aborted_reason {
            for p in &prepared {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                if matches!(
                    rec.stage,
                    TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Verifying
                        | TargetStage::Pending
                        | TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Deploying
                ) {
                    rec.stage = if is_cancel_abort {
                        TargetStage::Cancelled
                    } else {
                        TargetStage::Skipped
                    };
                    rec.error = Some(reason.clone());
                    emit_target(p.idx, &rec);
                }
            }
        }
        if deploy_all_ok && !cancelled {
            staging_guard.mark_succeeded();
        } else {
            staging_guard.cleanup_now();
            if deployed_labels.is_empty() {
                emit_log(
                    "[CD 原子性] 首个待发布目标未通过，已阻断后续目标部署并清理全部远端暂存制品（服务器未发生后续变更）。"
                        .into(),
                );
            } else {
                emit_log(format!(
                    "[CD 原子性提醒] 以下目标已完成远端部署：[{}]，因后续目标失败已阻断其余目标并清理剩余暂存制品；如需整体回退，请在「运维」抽屉执行对应模块 rollback。",
                    deployed_labels.join("、")
                ));
            }
        }
    } else if let Some(ref server) = env.server
        && is_dry
    {
        for p in &prepared {
            let idx = p.idx;
            let req = &requests[idx];
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            let plan = cd::validate_cd_target_plan(server, &env.id, &req.config);
            let detail = match plan {
                Ok(pl) => {
                    let mut segs = Vec::new();
                    if let Some(dest) = pl.resolved_dest {
                        segs.push(format!("落盘路径 {dest}"));
                    }
                    if let Some(cmd) = pl.command_preview {
                        segs.push(format!("远端命令 {cmd}"));
                    }
                    if segs.is_empty() {
                        format!("上传目录 {}", server.remote_upload_dir.trim())
                    } else {
                        segs.join(" · ")
                    }
                }
                Err(e) => format!("预检异常 · {e}"),
            };
            emit_log(format!(
                "[{}] 预演通过 · 目标服务器 {}@{}:{} · {detail}",
                req.config.repo_rel,
                server.user.trim(),
                server.host.trim(),
                server.port,
            ));
            rec.stage = TargetStage::Passed;
            emit_target(idx, &rec);
        }
    } else {
        let mut legacy_aborted: Option<(bool, String)> = None;
        for p in &prepared {
            let idx = p.idx;
            let req = &requests[idx];
            let mut rec = records
                .lock()
                .ok()
                .and_then(|l| l.get(idx).cloned())
                .unwrap_or_default();
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                rec.stage = TargetStage::Cancelled;
                rec.error = Some("用户中止".into());
                emit_target(idx, &rec);
                legacy_aborted = Some((true, "用户中止，已取消后续目标发布".into()));
                break;
            }
            let cmd_template: Option<Vec<String>> = if !req.config.deploy_cmd_override.is_empty() {
                Some(req.config.deploy_cmd_override.clone())
            } else if let Some(script) = env
                .deploy_script
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let mut v = vec![script.to_owned()];
                v.extend(env.deploy_args.clone());
                Some(v)
            } else {
                None
            };
            let Some(tpl) = cmd_template else {
                if is_dry {
                    emit_log(format!(
                        "[{}] 预演通过（未配置发布脚本，仅完成分支/工作树与环境预检）",
                        req.config.repo_rel
                    ));
                    rec.stage = TargetStage::Passed;
                } else {
                    emit_log(format!(
                        "[{}] 未配置发布脚本，已保留构建制品，请在环境或单仓配置中设置发布入口",
                        req.config.repo_rel
                    ));
                    rec.stage = TargetStage::Skipped;
                    rec.error = Some("未配置发布脚本".into());
                    deploy_all_ok = false;
                }
                emit_target(idx, &rec);
                continue;
            };
            let art_str = p
                .artifact
                .as_ref()
                .map(|a| a.display().to_string())
                .unwrap_or_else(|| req.config.artifact_path.clone());
            let extra_str = p
                .extra_artifact
                .as_ref()
                .map(|a| a.display().to_string())
                .unwrap_or_default();
            let argv = expand_deploy_args(
                &tpl,
                &env.id,
                &req.config.deploy_target_key,
                &art_str,
                &extra_str,
                &p.work_dir.display().to_string(),
                &rec.branch,
                &rec.commit_oid,
                is_dry,
            );
            rec.stage = TargetStage::Deploying;
            emit_target(idx, &rec);
            emit_log(format!(
                "[{}] {} · {}",
                req.config.repo_rel,
                if is_dry {
                    "执行预演命令"
                } else {
                    "执行发布命令"
                },
                argv.join(" ")
            ));
            let started = Instant::now();
            let target_log = writer.as_ref().map(|w| w.target_log_path(&req.config.id));
            match run_streaming_cmd(
                &argv,
                &p.work_dir,
                &resources,
                Some(&req.config),
                &ctx.toolchain,
                &extra_tool_bins,
                target_log.as_deref(),
                false,
                &active_scrubber,
                &cancel,
                None,
                &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
            ) {
                Ok(()) => {
                    rec.stage = TargetStage::Passed;
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    if let Some(ref w) = writer {
                        w.write_meta(&DeployMetaLine {
                            env: env.id.clone(),
                            mode: mode.key().into(),
                            target: rec.id.clone(),
                            repo: rec.repo_rel.clone(),
                            branch: rec.branch.clone(),
                            commit: rec.commit_oid.clone(),
                            base_oid: rec.base_dev_oid.clone(),
                            release_branch: rec.release_branch.clone(),
                            included: rec.included_commits.clone(),
                            dropped: rec.dropped_commits.clone(),
                            passed: true,
                        });
                    }
                    emit_target(idx, &rec);
                }
                Err(e) => {
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    if is_int {
                        cancelled = true;
                        rec.stage = TargetStage::Cancelled;
                        legacy_aborted = Some((true, "用户中止，已取消后续目标发布".into()));
                    } else {
                        deploy_all_ok = false;
                        rec.stage = TargetStage::Failed;
                        rec.failed_stage = Some(TargetStage::Deploying);
                        legacy_aborted = Some((
                            false,
                            format!("因前置目标「{}」发布失败已阻断后续发布", req.config.label),
                        ));
                    }
                    rec.error = Some(e.to_string());
                    rec.elapsed_ms += started.elapsed().as_millis() as u64;
                    emit_target(idx, &rec);
                    emit_log(format!(
                        "[{}] 发布未通过 · {e}（已停止后续目标）",
                        req.config.repo_rel
                    ));
                    break;
                }
            }
        }
        if let Some((is_cancel_abort, reason)) = legacy_aborted {
            for p in &prepared {
                let mut rec = records
                    .lock()
                    .ok()
                    .and_then(|l| l.get(p.idx).cloned())
                    .unwrap_or_default();
                if matches!(
                    rec.stage,
                    TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Verifying
                        | TargetStage::Pending
                        | TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Deploying
                ) {
                    rec.stage = if is_cancel_abort {
                        TargetStage::Cancelled
                    } else {
                        TargetStage::Skipped
                    };
                    rec.error = Some(reason.clone());
                    emit_target(p.idx, &rec);
                }
            }
        }
    }

    cleanup_prepared(prepared);
    let _ = fs::remove_dir_all(ctx.tmp_root.join(&run_id));
    let passed = build_all_ok && deploy_all_ok && !cancelled;
    emit_log(format!(
        "=== {}结束 · {} ===",
        mode.label(),
        if passed {
            "全部通过"
        } else if cancelled {
            "已中止"
        } else {
            "存在失败或待处理项"
        }
    ));
    finish(passed, cancelled)
}
