//! CI/CD 工作区配置、环境模型、运行记录与本地持久化接口。

use super::{CdToolOverrides, CicdToolchainConfig, DeployStage, ServerSshConfig};
use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use gitspace_domain::WorkspaceKey;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

/// 部署环境定义（不含任何凭据，仅引用外部配置文件路径）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
pub(super) fn default_five() -> usize {
    5
}
pub(super) fn default_thirty() -> usize {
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
pub(super) fn default_origin() -> String {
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// 按仓库相对路径映射的 `git.generated_files` 规则，用于构建前豁免与构建后洁净差集还原。
    pub generated_files_by_repo: std::collections::BTreeMap<String, Vec<String>>,
}

impl LocalRegistry {
    /// 读取本区 CI/CD 配置（兼容 `schema_version = 2` 并自动投影为 v1 兼容视图；缺失时返回默认值）。
    pub fn load_cicd_config(&self, key: WorkspaceKey) -> io::Result<CicdWorkspaceConfig> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(CicdWorkspaceConfig::default());
        }
        let cfg_path = dir.join("cicd-config.json");
        if !cfg_path.is_file() {
            return Ok(CicdWorkspaceConfig::default());
        }
        let raw = fs::read_to_string(&cfg_path)?;
        let val: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("CI/CD JSON 损坏 · 第 {} 行", e.line()),
                ));
            }
        };
        let version = val
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1);
        if version == 2 {
            let v2 = self.load_cicd_config_v2(key)?;
            return Ok(crate::cicd::v2::project_v2_to_v1(&v2));
        }
        match serde_json::from_value::<CicdWorkspaceConfig>(val) {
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
            Ok(_) | Err(_) => Err(io::Error::other("CI/CD 配置模型或版本无效")),
        }
    }

    /// 原子保存本区 CI/CD 配置。
    pub fn save_cicd_config(&self, key: WorkspaceKey, cfg: &CicdWorkspaceConfig) -> io::Result<()> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let mut clean = cfg.clone();
        let _guard = super::DirLockGuard::acquire(dir.join("cicd-config.lock"))?;
        let path = dir.join("cicd-config.json");
        if path.try_exists()? {
            let v: serde_json::Value =
                serde_json::from_slice(&fs::read(&path)?).map_err(io::Error::other)?;
            if v.get("schema_version").is_some_and(|n| n != 1) {
                return Err(io::Error::other("旧版入口不可覆盖 v2 配置"));
            }
            self.load_cicd_config(key)?;
        }
        clean.schema_version = 1;
        write_json(&dir.join("cicd-config.json"), &clean, true)
    }

    /// 读取本区最近 CI/CD 运行记录（最多 30 条，最新在前；损坏时自动备份）。
    pub fn load_cicd_runs(&self, key: WorkspaceKey) -> io::Result<Vec<CicdRunRecord>> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(Vec::new());
        }
        let path = dir.join("cicd-runs.json");
        match read_json::<Vec<CicdRunRecord>>(&path) {
            Ok(runs) => Ok(runs),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => {
                crate::registry::backup_corrupt_json(&path);
                Ok(Vec::new())
            }
        }
    }

    /// 追加一条运行记录并保留最近 30 条（受 `cicd-runs.lock` 文件锁串行保护）。
    pub fn append_cicd_run(&self, key: WorkspaceKey, mut rec: CicdRunRecord) -> io::Result<()> {
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let _guard = super::DirLockGuard::acquire(dir.join("cicd-runs.lock"))?;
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
