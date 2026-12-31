//! CI/CD v2 四层声明式领域模型：`Pipeline` → `Job`（DAG 节点）→ `Step`（类型化步骤）+
//! `EnvironmentProfile` / `ConnectionProfile`（多协议连接档案）。
//! 所有持久化结构禁止保存明文密码、密钥或私有令牌，凭据仅通过 `${{ secrets.<KEY> }}` 引用。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_schema_v2() -> u32 {
    2
}
fn default_one() -> usize {
    1
}
fn default_two() -> usize {
    2
}
fn default_four() -> usize {
    4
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
fn default_ssh_port() -> u16 {
    22
}
fn default_upload_dir() -> String {
    "/tmp".into()
}
fn default_health_timeout() -> u64 {
    120
}
fn default_http_timeout() -> u64 {
    60
}
fn default_origin() -> String {
    "origin".into()
}
fn default_http_method() -> String {
    "GET".into()
}
fn default_post_method() -> String {
    "POST".into()
}
fn default_expected_statuses() -> Vec<u16> {
    vec![200, 201, 204]
}
fn default_retry_statuses() -> Vec<u16> {
    vec![0, 502, 503, 504]
}
fn default_wait_max_secs() -> u64 {
    300
}
fn default_wait_interval_secs() -> u64 {
    3
}
fn default_bump_commit_msg() -> String {
    "chore(release): bump ${{ job.id }} to ${{ version.name }}".into()
}

/// 构建分支存在未提交变更时的处理策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirtyPolicyV2 {
    /// 检测到未提交变更立即失败（默认安全策略）。
    #[default]
    Fail,
    /// 自动丢弃未提交变更（`git reset --hard` + `git clean -fd`，保留 `.gitignore` 缓存）后继续。
    DiscardAndContinue,
    /// 保留当前磁盘变更直接构建（开启构建前拉取时仍会安全拦截）。
    KeepAndBuild,
}

impl DirtyPolicyV2 {
    /// 中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Fail => "直接失败",
            Self::DiscardAndContinue => "丢弃并继续",
            Self::KeepAndBuild => "保留按磁盘构建",
        }
    }
}

/// 本机构建工具链继承与 `mise` 配置（纯领域配置镜像）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainConfigV2 {
    /// 是否自动从用户登录 Shell 继承 `PATH` 与常用环境目录。
    #[serde(default = "default_true")]
    pub inherit_login_shell: bool,
    /// 自定义 `mise` 可执行文件路径（可选）。
    #[serde(default)]
    pub mise_bin_override: Option<String>,
    /// 执行构建/脚本时是否自动通过 `mise` 激活项目工具版本。
    #[serde(default = "default_true")]
    pub use_mise_exec: bool,
    /// 用户显式追加的 `PATH` 目录列表。
    #[serde(default)]
    pub extra_paths: Vec<String>,
    /// 用户显式覆写的非密构建环境变量（如 `JAVA_HOME`、`MAVEN_HOME`）。
    #[serde(default)]
    pub env_overrides: BTreeMap<String, String>,
}

impl Default for ToolchainConfigV2 {
    /// 返回默认安全工具链继承策略。
    fn default() -> Self {
        Self {
            inherit_login_shell: true,
            mise_bin_override: None,
            use_mise_exec: true,
            extra_paths: Vec::new(),
            env_overrides: BTreeMap::new(),
        }
    }
}

/// 工作区级执行器资源预算与默认策略。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerConfig {
    /// 本地重构建步骤（命令执行 / 归档打包）并行上限。
    #[serde(default = "default_one")]
    pub build_jobs: usize,
    /// SSH/SCP 上传步骤独立并行上限（1–6）。
    #[serde(default = "default_two")]
    pub upload_jobs: usize,
    /// 远端部署 / HTTP API / 本地脚本步骤独立并行上限（1–8，默认 4）。
    #[serde(default = "default_four")]
    pub deploy_jobs: usize,
    /// 单个构建任务内部工作线程数。
    #[serde(default = "default_two")]
    pub build_workers: usize,
    /// Node 堆内存上限（MiB）。
    #[serde(default = "default_node_heap")]
    pub node_heap_mb: usize,
    /// JVM 堆内存上限（MiB）。
    #[serde(default = "default_jvm_heap")]
    pub jvm_heap_mb: usize,
    /// macOS 下使用低优先级 `nice -n 10` 执行构建。
    #[serde(default = "default_true")]
    pub background_nice: bool,
    /// 是否全局启用构建缓存提示与内容指纹缓存。
    #[serde(default = "default_true")]
    pub use_cache: bool,
    /// 自定义日志根目录（留空使用工作区私有目录）。
    #[serde(default)]
    pub log_dir: Option<String>,
    /// 自定义产物根目录（留空使用工作区私有目录）。
    #[serde(default)]
    pub artifact_dir: Option<String>,
    /// 可选独立部署克隆仓根目录。
    #[serde(default)]
    pub deploy_repos_root: Option<String>,
    /// 保留最近产物运行份数。
    #[serde(default = "default_five")]
    pub keep_runs: usize,
    /// 保留最近日志运行份数。
    #[serde(default = "default_thirty")]
    pub keep_logs: usize,
    /// 以主检出分支构建前是否默认执行 `fetch` + `ff-only` 拉取。
    #[serde(default)]
    pub pull_before_primary_build: bool,
    /// 流水线默认快速失败策略（原子运行）。
    #[serde(default = "default_true")]
    pub fail_fast: bool,
    /// 工作区默认脏工作区处理策略。
    #[serde(default)]
    pub dirty_branch_policy: DirtyPolicyV2,
    /// 是否允许流水线 `VersionBump` 等步骤自动执行 `git commit && git push`（默认关闭）。
    #[serde(default)]
    pub allow_ci_git_push: bool,
    /// 本机构建工具链配置。
    #[serde(default)]
    pub toolchain: ToolchainConfigV2,
}

impl Default for RunnerConfig {
    /// 返回适配受限内存环境的安全默认执行器配置。
    fn default() -> Self {
        Self {
            build_jobs: 1,
            upload_jobs: 2,
            deploy_jobs: default_four(),
            build_workers: 2,
            node_heap_mb: default_node_heap(),
            jvm_heap_mb: default_jvm_heap(),
            background_nice: true,
            use_cache: true,
            log_dir: None,
            artifact_dir: None,
            deploy_repos_root: None,
            keep_runs: default_five(),
            keep_logs: default_thirty(),
            pull_before_primary_build: false,
            fail_fast: true,
            dirty_branch_policy: DirtyPolicyV2::Fail,
            allow_ci_git_push: false,
            toolchain: ToolchainConfigV2::default(),
        }
    }
}

/// SSH 认证方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuthModeV2 {
    /// SSH 密钥认证（默认）。
    #[default]
    Key,
    /// SSH 密码认证（仅运行时从外部 `0600` 文件注入环境变量）。
    Password,
}

impl SshAuthModeV2 {
    /// 中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Key => "SSH 密钥",
            Self::Password => "SSH 密码",
        }
    }
}

/// 远端快捷运维命令模板。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteOpsTemplatesV2 {
    /// 查看服务状态命令模板。
    #[serde(default)]
    pub status_cmd: Option<String>,
    /// 列出可回滚备份命令模板。
    #[serde(default)]
    pub list_backups_cmd: Option<String>,
    /// 回滚版本命令模板（支持 `{version}`）。
    #[serde(default)]
    pub rollback_cmd: Option<String>,
    /// 查看服务日志命令模板。
    #[serde(default)]
    pub service_logs_cmd: Option<String>,
}

/// SSH 主机连接配置（严禁包含任何明文密码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConnectionSpec {
    /// 主机 IP 或域名。
    #[serde(default)]
    pub host: String,
    /// SSH 端口（默认 `22`）。
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    /// SSH 登录用户名。
    #[serde(default)]
    pub user: String,
    /// 认证方式。
    #[serde(default)]
    pub auth_mode: SshAuthModeV2,
    /// 可选私钥文件路径。
    #[serde(default)]
    pub ssh_key_path: Option<String>,
    /// 是否使用 `sudo` 执行远端部署动作。
    #[serde(default)]
    pub use_sudo: bool,
    /// 外部 `0600` 凭据文件中的环境变量前缀（如 `TEST` / `PROD`）。
    #[serde(default)]
    pub conf_prefix: String,
    /// 远端应用部署根目录（绝对 POSIX 路径）。
    #[serde(default)]
    pub remote_app_dir: String,
    /// 远端暂存上传目录（绝对 POSIX 路径，默认 `/tmp`）。
    #[serde(default = "default_upload_dir")]
    pub remote_upload_dir: String,
    /// 部署成功后是否保留远端暂存包。
    #[serde(default)]
    pub keep_uploaded_artifact: bool,
    /// 远端部署脚本绝对路径。
    #[serde(default)]
    pub remote_script: String,
    /// 远端部署脚本参数模板列表。
    #[serde(default)]
    pub remote_script_args: Vec<String>,
    /// 可选自定义远端预检命令。
    #[serde(default)]
    pub preflight_cmd: Option<String>,
    /// 可选默认 HTTP 健康检查 URL。
    #[serde(default)]
    pub health_check_url: Option<String>,
    /// 健康检查超时秒数。
    #[serde(default = "default_health_timeout")]
    pub health_timeout_secs: u64,
    /// 远端快捷运维命令模板。
    #[serde(default)]
    pub remote_ops: RemoteOpsTemplatesV2,
}

impl Default for SshConnectionSpec {
    /// 返回空主机安全默认 SSH 连接配置。
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_ssh_port(),
            user: String::new(),
            auth_mode: SshAuthModeV2::Key,
            ssh_key_path: None,
            use_sudo: false,
            conf_prefix: String::new(),
            remote_app_dir: String::new(),
            remote_upload_dir: default_upload_dir(),
            keep_uploaded_artifact: false,
            remote_script: String::new(),
            remote_script_args: Vec::new(),
            preflight_cmd: None,
            health_check_url: None,
            health_timeout_secs: default_health_timeout(),
            remote_ops: RemoteOpsTemplatesV2::default(),
        }
    }
}

/// HTTP API 连接档案（用于 OTA 更新包上传、网关鉴权、API 发布等）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpApiConnectionSpec {
    /// API 根地址（仅允许 `http://` 或 `https://`）。
    #[serde(default)]
    pub base_url: String,
    /// 单次请求超时秒数（默认 `60`）。
    #[serde(default = "default_http_timeout")]
    pub timeout_secs: u64,
    /// 默认请求头模板（值可含 `${{ secrets.<KEY> }}`）。
    #[serde(default)]
    pub default_headers: BTreeMap<String, String>,
    /// 是否校验 TLS 证书（默认 `true`）。
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    /// 外部 `0600` `.conf` 环境变量前缀（可选）。
    #[serde(default)]
    pub conf_prefix: String,
}

impl Default for HttpApiConnectionSpec {
    /// 返回安全的默认 HTTP API 连接档案。
    fn default() -> Self {
        Self {
            base_url: String::new(),
            timeout_secs: default_http_timeout(),
            default_headers: BTreeMap::new(),
            verify_tls: true,
            conf_prefix: String::new(),
        }
    }
}

/// Webhook 连接档案。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookConnectionSpec {
    /// Webhook 目标地址。
    #[serde(default)]
    pub url: String,
    /// HTTP 方法（默认 `POST`）。
    #[serde(default = "default_post_method")]
    pub method: String,
    /// 默认请求头模板。
    #[serde(default)]
    pub default_headers: BTreeMap<String, String>,
    /// 超时秒数。
    #[serde(default = "default_http_timeout")]
    pub timeout_secs: u64,
}

impl Default for WebhookConnectionSpec {
    /// 返回默认 POST Webhook 连接档案。
    fn default() -> Self {
        Self {
            url: String::new(),
            method: default_post_method(),
            default_headers: BTreeMap::new(),
            timeout_secs: default_http_timeout(),
        }
    }
}

/// 本地兼容脚本连接档案。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalScriptConnectionSpec {
    /// 本地可执行脚本绝对或相对路径。
    #[serde(default)]
    pub script_path: String,
    /// 默认参数模板列表。
    #[serde(default)]
    pub default_args: Vec<String>,
}

/// 多协议连接具体类型。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConnectionKind {
    /// SSH/SCP 服务器主机连接。
    SshHost(Box<SshConnectionSpec>),
    /// HTTP API 接口连接。
    HttpApi(HttpApiConnectionSpec),
    /// Webhook 通知连接。
    Webhook(WebhookConnectionSpec),
    /// 本地兼容发布脚本连接。
    LocalScript(LocalScriptConnectionSpec),
}

impl ConnectionKind {
    /// 中文连接类型标签。
    pub fn label(&self) -> &'static str {
        match self {
            Self::SshHost(_) => "SSH 主机",
            Self::HttpApi(_) => "HTTP API",
            Self::Webhook(_) => "Webhook",
            Self::LocalScript(_) => "本地脚本",
        }
    }

    /// 紧凑摘要文本（绝不含凭据）。
    pub fn summary(&self) -> String {
        match self {
            Self::SshHost(s) => {
                if s.host.trim().is_empty() {
                    "未配置主机".into()
                } else {
                    format!("{}@{}:{}", s.user.trim(), s.host.trim(), s.port)
                }
            }
            Self::HttpApi(h) => {
                if h.base_url.trim().is_empty() {
                    "未配置 API 地址".into()
                } else {
                    h.base_url.trim().to_owned()
                }
            }
            Self::Webhook(w) => {
                if w.url.trim().is_empty() {
                    "未配置 Webhook 地址".into()
                } else {
                    format!("{} {}", w.method.trim(), w.url.trim())
                }
            }
            Self::LocalScript(l) => {
                if l.script_path.trim().is_empty() {
                    "未配置脚本路径".into()
                } else {
                    l.script_path.trim().to_owned()
                }
            }
        }
    }
}

/// 环境下的具名多协议连接档案。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    /// 稳定连接 ID（供步骤 `connection_id` 引用）。
    pub id: String,
    /// 中文显示名称。
    pub name: String,
    /// 连接协议与参数。
    pub kind: ConnectionKind,
}

/// 部署环境档案（可挂接任意数量的 SSH、HTTP API、Webhook 与本地脚本连接）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentProfile {
    /// 逻辑凭据名到外部凭据文件键名的映射，绝不存储凭据值。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_bindings: BTreeMap<String, String>,
    /// 稳定环境 ID（如 `test`、`prod`）。
    pub id: String,
    /// 中文显示名称。
    pub name: String,
    /// 是否为正式环境（高风险二次确认与红色警示）。
    #[serde(default)]
    pub production: bool,
    /// 执行真实发布前是否要求显式审批确认。
    #[serde(default)]
    pub require_approval: bool,
    /// 外部受控 `0600` 凭据文件路径（不存入任何密码明文）。
    #[serde(default)]
    pub credentials_file: Option<String>,
    /// 是否强制要求凭据文件 Unix 权限为 `0600`。
    #[serde(default = "default_true")]
    pub require_0600: bool,
    /// 非敏感环境变量表（通过 `${{ env.vars.<KEY> }}` 引用）。
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    /// 本环境挂载的多协议连接档案集合。
    #[serde(default)]
    pub connections: Vec<ConnectionProfile>,
}

impl EnvironmentProfile {
    /// 查找本环境下首个 SSH 主机连接。
    pub fn first_ssh(&self) -> Option<(&ConnectionProfile, &SshConnectionSpec)> {
        self.connections.iter().find_map(|c| match &c.kind {
            ConnectionKind::SshHost(s) => Some((c, s.as_ref())),
            _ => None,
        })
    }

    /// 查找本环境下首个 HTTP API 连接。
    pub fn first_http_api(&self) -> Option<(&ConnectionProfile, &HttpApiConnectionSpec)> {
        self.connections.iter().find_map(|c| match &c.kind {
            ConnectionKind::HttpApi(h) => Some((c, h)),
            _ => None,
        })
    }

    /// 按 ID 查找连接档案。
    pub fn find_connection(&self, id: &str) -> Option<&ConnectionProfile> {
        self.connections.iter().find(|c| c.id == id)
    }
}

/// 流水线运行时输入参数声明。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineInputSpec {
    /// 参数键名（通过 `${{ inputs.<key> }}` 引用）。
    pub key: String,
    /// 中文标签。
    pub label: String,
    /// 默认值（可选）。
    #[serde(default)]
    pub default_value: Option<String>,
    /// 是否必填。
    #[serde(default)]
    pub required: bool,
}

/// 画布视觉分组泳道（仅影响视觉排列，绝不隐式篡改 DAG 依赖边）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineLane {
    /// 泳道 ID。
    pub id: String,
    /// 泳道显示名称。
    pub name: String,
    /// 视觉排序序号。
    #[serde(default)]
    pub order: i32,
}

/// 流水线阶段列定义（驱动二维「服务泳道 × 阶段列」矩阵编排与列级同步栅栏调度）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSpec {
    /// 流水线内唯一阶段 ID（如 `build`、`upload`、`deploy-backend`、`deploy-other`）。
    pub id: String,
    /// 中文阶段名称（如 `1. 构建`、`2. 上传`、`3. 后端部署`、`4. 其他端部署`）。
    pub name: String,
    /// 从左到右列排序号。
    #[serde(default)]
    pub order: i32,
    /// 列级同步栅栏开关（方案 C）：
    /// `true` 表示本列所有节点必须等待前面各列全部已启用节点成功后才执行；
    /// `false` 表示流式推进（各服务行仅按自身显式 `needs` 独立推进）。
    #[serde(default)]
    pub barrier: bool,
}

/// 返回方案 C 标准 4 列矩阵阶段定义：
/// `1. 构建 (流式)` → `2. 上传 (流式)` → `3. 后端部署 (栅栏)` → `4. 其他端部署 (栅栏)`。
pub fn default_matrix_stages() -> Vec<StageSpec> {
    vec![
        StageSpec {
            id: "build".into(),
            name: "1. 构建".into(),
            order: 0,
            barrier: false,
        },
        StageSpec {
            id: "upload".into(),
            name: "2. 上传".into(),
            order: 1,
            barrier: false,
        },
        StageSpec {
            id: "deploy-backend".into(),
            name: "3. 后端部署".into(),
            order: 2,
            barrier: true,
        },
        StageSpec {
            id: "deploy-other".into(),
            name: "4. 其他端部署".into(),
            order: 3,
            barrier: true,
        },
    ]
}

/// 画布节点左上角二维坐标（单位：逻辑像素）。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasPos {
    /// 横坐标。
    pub x: f32,
    /// 纵坐标。
    pub y: f32,
}

/// 依赖边触发条件。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyTrigger {
    /// 所有前置成功时触发（默认）。
    #[default]
    OnSuccess,
    /// 无论前置成败均触发（如清理/告警通知节点）。
    Always,
    /// 仅在前置失败时触发（如回滚/故障告警节点）。
    OnFailure,
}

impl DependencyTrigger {
    /// 中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::OnSuccess => "成功时",
            Self::Always => "总是",
            Self::OnFailure => "失败时",
        }
    }
}

/// DAG 节点的显式前置依赖边。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobDependency {
    /// 前置节点 `JobSpec.id`。
    pub job_id: String,
    /// 边触发条件。
    #[serde(default)]
    pub trigger: DependencyTrigger,
}

/// 节点绑定的工作区仓库与源码策略（`None` 表示纯运维/通知/聚合节点）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoBinding {
    /// 工作区已登记仓库相对路径。
    pub repo_rel: String,
    /// 默认开发分支短名（可选）。
    #[serde(default)]
    pub dev_branch: Option<String>,
    /// 远端名称（默认 `origin`）。
    #[serde(default = "default_origin")]
    pub remote_name: String,
    /// 可选独立未纳管部署克隆目录路径。
    #[serde(default)]
    pub reusable_deploy_dir: Option<String>,
    /// 单节点覆写：主检出构建前是否先拉取远程代码。
    #[serde(default)]
    pub pull_before_build: Option<bool>,
    /// 单节点覆写：未提交变更处理策略。
    #[serde(default)]
    pub dirty_policy: Option<DirtyPolicyV2>,
}

/// 节点或步骤失败重试策略。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// 最大重试次数（0 表示不重试）。
    #[serde(default)]
    pub max_retries: u32,
    /// 重试间隔秒数。
    #[serde(default)]
    pub backoff_secs: u64,
}

/// 节点对外声明的具名产物导出。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactExportSpec {
    /// 产物引用名（下游经 `${{ jobs.<job>.artifacts.<name>.path }}` 读取）。
    pub name: String,
    /// 产物路径模板。
    pub path: String,
}

/// 步骤所属生命周期阶段（用于 `BuildOnly` / `DeployOnly` / `DryRun` 安全过滤）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    /// 按步骤类型自动推断阶段（默认）。
    #[default]
    Auto,
    /// 预检/源码准备阶段。
    Preflight,
    /// 本地构建/版本/打包阶段。
    Build,
    /// 制品校验阶段。
    Verify,
    /// 远端上传/发布/HTTP 通知/审批阶段。
    Deploy,
}

impl StepPhase {
    /// 中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Preflight => "预检",
            Self::Build => "构建",
            Self::Verify => "校验",
            Self::Deploy => "发布",
        }
    }
}

/// 版本文件格式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionFileFormat {
    /// uni-app `manifest.config.ts`（单/双引号 `'versionName'` 与 `'versionCode'`）。
    #[default]
    UniAppManifestTs,
    /// 标准 JSON manifest（支持 `version.name`/`version.code` 或顶层 `version`）。
    JsonManifest,
}

/// 归档打包格式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    /// 标准 ZIP 静态包。
    #[default]
    Zip,
    /// 移动端 WGT 热更新包（本质为受控清洗 manifest 后的 ZIP）。
    Wgt,
}

/// 归档打包前的声明式 JSON 清洗变换。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveJsonTransform {
    /// 相对于源目录的 JSON 文件路径（如 `manifest.json`）。
    pub relative_path: String,
    /// 需要剥离删除的点分隔字段路径（如 `plus.distribute`）。
    #[serde(default)]
    pub delete_paths: Vec<String>,
    /// 必须存在且非空的点分隔字段路径（如 `id`、`version.name`、`version.code`）。
    #[serde(default)]
    pub required_paths: Vec<String>,
}

/// JSON 断言运算符。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "value", rename_all = "snake_case")]
pub enum JsonAssertOp {
    /// 路径必须存在（允许 null 以外的任何值）。
    Exists,
    /// 路径必须不存在（或为空）。
    NotExists,
    /// 路径值必须存在且非空字符串/非 null。
    NonEmpty,
    /// 路径字符串化后必须全等于指定值。
    Equals(String),
    /// 路径字符串化后必须属于给定候选集。
    In(Vec<String>),
}

/// 单条 JSON 断言规则（用于包内 manifest 校验与 HTTP 响应业务码断言）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonAssertion {
    /// 点分隔字段路径（支持可选 `$.` 前缀，如 `code`、`$.data.status`、`version.name`）。
    pub path: String,
    /// 断言条件。
    #[serde(flatten)]
    pub op: JsonAssertOp,
}

/// Multipart 文本表单字段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultipartField {
    /// 表单字段名。
    pub name: String,
    /// 字段值模板（支持 `${{ ... }}`）。
    pub value: String,
}

/// Multipart 文件上传字段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultipartFile {
    /// 表单字段名（如 `file`）。
    pub name: String,
    /// 本地文件路径模板。
    pub path: String,
    /// 可选 MIME 类型（如 `application/widget`）。
    #[serde(default)]
    pub content_type: Option<String>,
}

/// 从 HTTP JSON 响应提取输出变量的配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpExtractOutput {
    /// 写入 `step.outputs` / `job.outputs` 的键名。
    pub output_key: String,
    /// 点分隔 JSON 字段路径（如 `data.id`、`data.token`）。
    pub json_path: String,
    /// 仅用于通过业务校验的只读请求。按环境 ID 设置非敏感标量，旧配置默认严格提取。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fallback_by_env: BTreeMap<String, String>,
    /// 是否为敏感字段（为 `true` 时不落盘不展示并立即加入全局脱敏器）。
    #[serde(default)]
    pub secret: bool,
}

/// HTTP 接口就绪轮询策略。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpWaitPolicy {
    /// 最长等待秒数（默认 `300`）。
    #[serde(default = "default_wait_max_secs")]
    pub max_wait_secs: u64,
    /// 轮询间隔秒数（默认 `3`）。
    #[serde(default = "default_wait_interval_secs")]
    pub interval_secs: u64,
    /// 触发重试的 HTTP 状态码列表（`0` 表示网络/连接尚未就绪）。
    #[serde(default = "default_retry_statuses")]
    pub retry_statuses: Vec<u16>,
}

/// 步骤 1：Git 源码准备。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCheckoutStep {
    /// 覆写是否构建前拉取远程代码。
    #[serde(default)]
    pub pull_before_build: Option<bool>,
    /// 覆写未提交变更策略。
    #[serde(default)]
    pub dirty_policy: Option<DirtyPolicyV2>,
}

/// 步骤 2：结构化本地命令执行。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandStep {
    /// 结构化命令参数数组（不经 shell 拼接）。
    #[serde(default)]
    pub argv: Vec<String>,
    /// 可选工作目录相对仓库路径。
    #[serde(default)]
    pub cwd_rel: Option<String>,
    /// 附加环境变量（值支持 `${{ ... }}`）。
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// 可选前置命令（结构化 argv）。
    #[serde(default)]
    pub pre_cmd: Vec<String>,
    /// 是否启用内容指纹缓存。
    #[serde(default)]
    pub use_cache: bool,
    /// 命中/存储缓存对应的产物相对路径（启用 `use_cache` 时使用）。
    #[serde(default)]
    pub cache_artifact_path: Option<String>,
    /// 可选内部并发线程数覆写。
    #[serde(default)]
    pub workers_override: Option<usize>,
    /// 可选 Node 堆上限覆写（MiB）。
    #[serde(default)]
    pub node_heap_override_mb: Option<usize>,
    /// 可选 macOS 后台 I/O 调度覆写。
    #[serde(default)]
    pub background_io_override: Option<bool>,
}

/// 步骤 3：显式可选的版本号升位（默认关闭，推送受权限保护）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionBumpStep {
    /// 待读取/升位的版本文件相对路径（如 `manifest.config.ts`）。
    #[serde(default)]
    pub file_path: String,
    /// 版本文件解析格式。
    #[serde(default)]
    pub format: VersionFileFormat,
    /// 是否递增 `versionName` 补丁位（`x.y.z` → `x.y.(z+1)`）。
    #[serde(default = "default_true")]
    pub bump_patch: bool,
    /// 是否递增整型 `versionCode`。
    #[serde(default = "default_true")]
    pub bump_code: bool,
    /// 是否自动执行 `git commit && git push`（默认关闭，且强制要求开启全局推送授权）。
    #[serde(default)]
    pub auto_commit_push: bool,
    /// 提交信息模板。
    #[serde(default = "default_bump_commit_msg")]
    pub commit_message_template: String,
}

impl Default for VersionBumpStep {
    /// 返回默认安全的版本升位步骤配置（默认不提交不推送）。
    fn default() -> Self {
        Self {
            file_path: "manifest.config.ts".into(),
            format: VersionFileFormat::UniAppManifestTs,
            bump_patch: true,
            bump_code: true,
            auto_commit_push: false,
            commit_message_template: default_bump_commit_msg(),
        }
    }
}

/// 步骤 4：归档打包与声明式 JSON 清洗（ZIP / WGT）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivePackStep {
    /// 待打包源目录相对或绝对路径模板。
    #[serde(default)]
    pub source_path: String,
    /// 输出归档文件路径模板。
    #[serde(default)]
    pub output_path: String,
    /// 打包格式。
    #[serde(default)]
    pub format: ArchiveFormat,
    /// 打包前是否规范化 Unix 权限（`a+rX`）。
    #[serde(default = "default_true")]
    pub normalize_permissions: bool,
    /// 是否禁止源目录包含符号链接。
    #[serde(default)]
    pub forbid_symlinks: bool,
    /// 打包排除模式列表（传给 `zip -x`）。
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    /// 打包前需要清洗变换的 JSON 文件规则列表。
    #[serde(default)]
    pub json_transforms: Vec<ArchiveJsonTransform>,
    /// 导出的具名产物键名。
    #[serde(default)]
    pub artifact_name: String,
}

impl Default for ArchivePackStep {
    /// 返回默认 ZIP 归档打包步骤配置。
    fn default() -> Self {
        Self {
            source_path: "dist".into(),
            output_path: "${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}.zip".into(),
            format: ArchiveFormat::Zip,
            normalize_permissions: true,
            forbid_symlinks: false,
            exclude_patterns: vec![".DS_Store".into(), "*/.DS_Store".into()],
            json_transforms: Vec::new(),
            artifact_name: "package".into(),
        }
    }
}

/// 步骤 5：制品完整性与包内 JSON 断言校验。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactVerifyStep {
    /// 待校验制品路径模板。
    #[serde(default)]
    pub artifact_path: String,
    /// 是否校验 ZIP/JAR/WGT 魔数与 `unzip -tq` 完整性。
    #[serde(default = "default_true")]
    pub check_archive: bool,
    /// 目录制品是否禁止符号链接。
    #[serde(default)]
    pub forbid_symlinks: bool,
    /// 可选必需入口文件名（如 `index.html`）。
    #[serde(default)]
    pub required_entry: Option<String>,
    /// 可选入口文件必须包含的特征文本。
    #[serde(default)]
    pub entry_pattern: Option<String>,
    /// 可选需读取并执行 JSON 断言的包内文件名（如 `manifest.json`）。
    #[serde(default)]
    pub archive_json_entry: Option<String>,
    /// 对包内 JSON 执行的断言规则集合。
    #[serde(default)]
    pub json_assertions: Vec<JsonAssertion>,
    /// 是否计算 MD5 摘要（OTA 上传接口常用）。
    #[serde(default)]
    pub compute_md5: bool,
    /// 校验通过后注册到 Job 制品表的具名键（留空默认 `primary`）。
    #[serde(default)]
    pub artifact_name: Option<String>,
}

impl Default for ArtifactVerifyStep {
    /// 返回默认制品校验配置。
    fn default() -> Self {
        Self {
            artifact_path: String::new(),
            check_archive: true,
            forbid_symlinks: false,
            required_entry: None,
            entry_pattern: None,
            archive_json_entry: None,
            json_assertions: Vec::new(),
            compute_md5: false,
            artifact_name: Some("primary".into()),
        }
    }
}

/// 步骤 6：通过 SSH/SCP 上传制品至暂存目录。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshUploadStep {
    /// 引用的环境 `ConnectionProfile.id`（须为 `SshHost`）。
    #[serde(default)]
    pub connection_id: String,
    /// 本地产物路径模板。
    #[serde(default)]
    pub local_path: String,
    /// 可选自定义远端暂存文件名后缀。
    #[serde(default)]
    pub remote_staging_name: Option<String>,
}

/// 步骤 7：在远端 SSH 主机执行原子落盘/部署脚本与 HTTP 健康检查。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshExecStep {
    /// 可选交付约束，旧配置沿用原参数继承规则。
    #[serde(default)]
    pub delivery: super::delivery::DeliveryPolicy,
    /// 引用的环境 `ConnectionProfile.id`（须为 `SshHost`）。
    #[serde(default)]
    pub connection_id: String,
    /// 传给 `{target}` 的部署模块标识。
    #[serde(default)]
    pub target_key: String,
    /// 远端暂存文件路径模板（通常引用 `${{ steps.<upload>.outputs.remote_staged }}`）。
    #[serde(default)]
    pub remote_staged_path: String,
    /// 可选远端最终原子落盘路径模板。
    #[serde(default)]
    pub remote_dest_path: Option<String>,
    /// 可选单步远端脚本路径覆写。
    #[serde(default)]
    pub remote_script_override: Option<String>,
    /// 可选单步远端脚本参数模板覆写。
    #[serde(default)]
    pub remote_script_args: Vec<String>,
    /// 可选续跑回退本地制品路径模板（当引用的远端暂存来自历史运行且已被清理时自动快速补传）。
    #[serde(default)]
    pub fallback_local_path: Option<String>,
    /// 可选部署后 HTTP 健康检查 URL。
    #[serde(default)]
    pub post_deploy_health_url: Option<String>,
}

/// 步骤 8：通用 HTTP 请求执行器（支持鉴权、就绪轮询、Multipart 上传、业务码断言与字段提取）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequestStep {
    /// 可选引用的环境 `ConnectionProfile.id`（`HttpApi` 或 `Webhook`）。
    #[serde(default)]
    pub connection_id: Option<String>,
    /// HTTP 方法（`GET` / `POST` / `PUT` / `DELETE`）。
    #[serde(default = "default_http_method")]
    pub method: String,
    /// 完整 URL 或相对于连接 `base_url` 的路径模板。
    #[serde(default)]
    pub url: String,
    /// 附加请求头模板（含 token 时运行时经 `0600` 临时文件传递给 `curl -K`）。
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// 可选 JSON 请求体模板。
    #[serde(default)]
    pub body_json: Option<String>,
    /// Multipart 文本表单字段。
    #[serde(default)]
    pub multipart_fields: Vec<MultipartField>,
    /// Multipart 文件上传字段。
    #[serde(default)]
    pub multipart_files: Vec<MultipartFile>,
    /// 允许通过的 HTTP 状态码列表（默认 `[200, 201, 204]`）。
    #[serde(default = "default_expected_statuses")]
    pub expected_statuses: Vec<u16>,
    /// 对响应 JSON 体执行的业务断言（如 `code in [0, 200]`）。
    #[serde(default)]
    pub json_assertions: Vec<JsonAssertion>,
    /// 从响应 JSON 体提取到 `step.outputs` 的字段。
    #[serde(default)]
    pub extract_outputs: Vec<HttpExtractOutput>,
    /// 可选就绪轮询重试策略。
    #[serde(default)]
    pub wait_until_ready: Option<HttpWaitPolicy>,
}

impl Default for HttpRequestStep {
    /// 返回安全的默认 GET HTTP 请求步骤。
    fn default() -> Self {
        Self {
            connection_id: None,
            method: default_http_method(),
            url: String::new(),
            headers: BTreeMap::new(),
            body_json: None,
            multipart_fields: Vec::new(),
            multipart_files: Vec::new(),
            expected_statuses: default_expected_statuses(),
            json_assertions: Vec::new(),
            extract_outputs: Vec::new(),
            wait_until_ready: None,
        }
    }
}

/// 步骤 9：人工审批闸门。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalGateStep {
    /// 审批提示文案。
    #[serde(default)]
    pub message: String,
    /// 是否仅在正式环境中强制拦截。
    #[serde(default = "default_true")]
    pub require_in_production_only: bool,
}

impl Default for ApprovalGateStep {
    /// 返回默认仅正式环境拦截的人工审批步骤。
    fn default() -> Self {
        Self {
            message: "请确认已核验上游产物与变更范围，再继续发布。".into(),
            require_in_production_only: true,
        }
    }
}

/// 步骤 10：兼容外部本地脚本或 `mise` 任务。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalScriptStep {
    /// 可选引用的 `LocalScript` 连接 ID。
    #[serde(default)]
    pub connection_id: Option<String>,
    /// 可选显式本地脚本路径。
    #[serde(default)]
    pub script_path: Option<String>,
    /// 参数模板列表。
    #[serde(default)]
    pub args: Vec<String>,
    /// 若填写则改为执行本地 `mise run <mise_task>`。
    #[serde(default)]
    pub mise_task: Option<String>,
}

/// 类型化步骤载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepKind {
    /// Git 检出与源码准备。
    GitCheckout(GitCheckoutStep),
    /// 本地命令执行。
    Command(CommandStep),
    /// 可选版本升位（默认关闭，推送受权限保护）。
    VersionBump(VersionBumpStep),
    /// 归档打包与 JSON 清洗。
    ArchivePack(ArchivePackStep),
    /// 制品与包内 JSON 校验。
    ArtifactVerify(ArtifactVerifyStep),
    /// SSH/SCP 上传暂存。
    SshUpload(SshUploadStep),
    /// SSH 远端部署与健康检查。
    SshExec(SshExecStep),
    /// 通用 HTTP 请求 / 上传 / 断言 / 字段提取。
    HttpRequest(HttpRequestStep),
    /// 人工审批闸门。
    ApprovalGate(ApprovalGateStep),
    /// 本地脚本或 `mise` 任务兼容步骤。
    LocalScript(LocalScriptStep),
}

/// 步骤执行所属的独立资源并发池（避免慢部署占用本机构建名额）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepConcurrencyPool {
    /// 轻量步骤，不占重资源池（检出、版本读写、制品校验、审批闸门）。
    None,
    /// 本机重构建池（受 `RunnerConfig.build_jobs` 限制）。
    Build,
    /// 网络上传池（受 `RunnerConfig.upload_jobs` 限制）。
    Upload,
    /// 远端部署 / HTTP API / 脚本池（受 `RunnerConfig.deploy_jobs` 限制）。
    Deploy,
}

impl StepKind {
    /// 中文步骤类型名称。
    pub fn label(&self) -> &'static str {
        match self {
            Self::GitCheckout(_) => "Git 检出",
            Self::Command(_) => "命令执行",
            Self::VersionBump(_) => "版本升位",
            Self::ArchivePack(_) => "归档打包",
            Self::ArtifactVerify(_) => "制品校验",
            Self::SshUpload(_) => "SSH 上传",
            Self::SshExec(_) => "SSH 执行",
            Self::HttpRequest(_) => "HTTP 请求",
            Self::ApprovalGate(_) => "审批闸门",
            Self::LocalScript(_) => "本地脚本",
        }
    }

    /// 推导该步骤在自动模式下对应的默认生命周期阶段。
    pub fn effective_phase(&self, explicit: StepPhase) -> StepPhase {
        if explicit != StepPhase::Auto {
            return explicit;
        }
        match self {
            Self::GitCheckout(_) => StepPhase::Preflight,
            Self::Command(_) | Self::VersionBump(_) | Self::ArchivePack(_) => StepPhase::Build,
            Self::ArtifactVerify(_) => StepPhase::Verify,
            Self::SshUpload(_)
            | Self::SshExec(_)
            | Self::HttpRequest(_)
            | Self::ApprovalGate(_)
            | Self::LocalScript(_) => StepPhase::Deploy,
        }
    }

    /// 判断该步骤是否可能产生远端变更、外部脚本执行或代码推送等交付副作用（用于审批与人工验收保护门禁）。
    pub fn has_deploy_side_effect(&self) -> bool {
        match self {
            Self::SshUpload(_) | Self::SshExec(_) | Self::LocalScript(_) => true,
            Self::VersionBump(vb) => vb.auto_commit_push,
            Self::HttpRequest(h) => {
                let method = h.method.trim().to_ascii_uppercase();
                !matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS")
                    || h.body_json.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || !h.multipart_fields.is_empty()
                    || !h.multipart_files.is_empty()
            }
            Self::GitCheckout(_)
            | Self::Command(_)
            | Self::ArchivePack(_)
            | Self::ArtifactVerify(_)
            | Self::ApprovalGate(_) => false,
        }
    }

    /// 返回本步骤应受控的并发资源池类型。
    pub fn concurrency_pool(&self) -> StepConcurrencyPool {
        match self {
            Self::Command(_) | Self::ArchivePack(_) => StepConcurrencyPool::Build,
            Self::SshUpload(_) => StepConcurrencyPool::Upload,
            Self::SshExec(_) | Self::HttpRequest(_) | Self::LocalScript(_) => {
                StepConcurrencyPool::Deploy
            }
            Self::GitCheckout(_)
            | Self::VersionBump(_)
            | Self::ArtifactVerify(_)
            | Self::ApprovalGate(_) => StepConcurrencyPool::None,
        }
    }
}

/// 节点内的单个执行步骤。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSpec {
    /// 节点内唯一步骤 ID（供 `${{ steps.<id>.outputs.<key> }}` 引用）。
    pub id: String,
    /// 中文显示名称。
    pub name: String,
    /// 是否启用本步骤（禁用时跳过执行；`VersionBump` 禁用时仍会只读解析当前版本号）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 步骤所属阶段覆写。
    #[serde(default)]
    pub phase: StepPhase,
    /// 可选执行条件表达式。
    #[serde(default)]
    pub condition: Option<String>,
    /// 单步失败是否继续执行后续步骤。
    #[serde(default)]
    pub continue_on_error: bool,
    /// 可选单步超时秒数。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 步骤具体类型与参数。
    pub kind: StepKind,
}

/// 流水线 DAG 中的单个节点（Job）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    /// 流水线内唯一节点 ID。
    pub id: String,
    /// 中文显示名称。
    pub name: String,
    /// 是否勾选参与运行。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 可选所属阶段列 ID（对应 `PipelineSpec.stages` 中的 `id`）。
    #[serde(default)]
    pub stage_id: Option<String>,
    /// 可选视觉分组泳道 ID。
    #[serde(default)]
    pub lane_id: Option<String>,
    /// 可选逻辑组件/服务分组键（用于关联同一服务的构建/上传/部署节点、联动勾选与部署提取回填）。
    #[serde(default)]
    pub group_key: Option<String>,
    /// 画布坐标（`None` 时由分层自动布局计算）。
    #[serde(default)]
    pub ui_pos: Option<CanvasPos>,
    /// 显式前置依赖边集合。
    #[serde(default)]
    pub needs: Vec<JobDependency>,
    /// 可选绑定的仓库及源码策略（`None` 表示纯运维/通知/聚合节点）。
    #[serde(default)]
    pub repo_binding: Option<RepoBinding>,
    /// 并发互斥锁分组名（同名节点严格串行，如 `ssh:default`）。
    #[serde(default)]
    pub resource_group: Option<String>,
    /// 可选运行条件表达式。
    #[serde(default)]
    pub condition: Option<String>,
    /// 可选节点超时秒数。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 失败重试策略。
    #[serde(default)]
    pub retry: RetryPolicy,
    /// 节点失败后是否允许继续（不阻断流水线）。
    #[serde(default)]
    pub continue_on_error: bool,
    /// 节点内部有序步骤链。
    #[serde(default)]
    pub steps: Vec<StepSpec>,
    /// 节点对外具名产物声明。
    #[serde(default)]
    pub artifacts: Vec<ArtifactExportSpec>,
}

/// 一条完整的声明式 CI/CD 流水线。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PipelineSpec {
    /// 流水线稳定 ID。
    pub id: String,
    /// 中文名称。
    pub name: String,
    /// 可选描述。
    #[serde(default)]
    pub description: Option<String>,
    /// 任一节点失败时是否立即中止其余在途与待运行节点。
    #[serde(default = "default_true")]
    pub fail_fast: bool,
    /// 运行时输入参数声明。
    #[serde(default)]
    pub inputs: Vec<PipelineInputSpec>,
    /// 视觉分组泳道列表。
    #[serde(default)]
    pub lanes: Vec<PipelineLane>,
    /// 二维矩阵阶段列定义（含列级同步栅栏开关；为空时按纯 DAG 模式兼容调度）。
    #[serde(default)]
    pub stages: Vec<StageSpec>,
    /// DAG 节点集合。
    #[serde(default)]
    pub jobs: Vec<JobSpec>,
}

/// 工作区级 CI/CD v2 完整配置（`<workspace_uid>/cicd-config.json`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CicdWorkspaceConfigV2 {
    /// 版本化步骤组与实例关联。执行仍只读取已确认的普通步骤。
    #[serde(default)]
    pub library: super::composition::Library,
    /// 来自实际读取字节的乐观并发版本。首次创建为 None，不接受配置文件自报。
    #[serde(skip)]
    pub revision: Option<String>,
    /// 架构版本（固定为 `2`）。
    #[serde(default = "default_schema_v2")]
    pub schema_version: u32,
    /// 全局执行器资源与默认策略。
    #[serde(default)]
    pub runner: RunnerConfig,
    /// 环境与多协议连接清单。
    #[serde(default)]
    pub environments: Vec<EnvironmentProfile>,
    /// 流水线清单。
    #[serde(default)]
    pub pipelines: Vec<PipelineSpec>,
    /// 当前默认选中的流水线 ID。
    #[serde(default)]
    pub active_pipeline_id: Option<String>,
    /// 额外登记的外部独立 Bash 脚本路径列表。
    #[serde(default)]
    pub external_bash_scripts: Vec<String>,
}

impl Default for CicdWorkspaceConfigV2 {
    /// 返回含默认测试/正式环境与一条空白主流水线的 v2 配置。
    fn default() -> Self {
        Self {
            schema_version: 2,
            revision: None,
            library: Default::default(),
            runner: RunnerConfig::default(),
            environments: default_environments_v2(),
            pipelines: vec![PipelineSpec {
                id: "main".into(),
                name: "默认发布流水线".into(),
                description: None,
                fail_fast: true,
                inputs: Vec::new(),
                lanes: Vec::new(),
                stages: default_matrix_stages(),
                jobs: Vec::new(),
            }],
            active_pipeline_id: Some("main".into()),
            external_bash_scripts: Vec::new(),
        }
    }
}

impl CicdWorkspaceConfigV2 {
    /// 返回当前活动流水线引用。
    pub fn active_pipeline(&self) -> Option<&PipelineSpec> {
        if let Some(id) = self.active_pipeline_id.as_deref()
            && let Some(p) = self.pipelines.iter().find(|p| p.id == id)
        {
            return Some(p);
        }
        self.pipelines.first()
    }

    /// 返回当前活动流水线可变引用。
    pub fn active_pipeline_mut(&mut self) -> Option<&mut PipelineSpec> {
        if let Some(id) = self.active_pipeline_id.as_deref()
            && let Some(pos) = self.pipelines.iter().position(|p| p.id == id)
        {
            return self.pipelines.get_mut(pos);
        }
        self.pipelines.first_mut()
    }
}

/// 返回通用默认测试与正式双环境（不含任何客户主机或凭据）。
pub fn default_environments_v2() -> Vec<EnvironmentProfile> {
    vec![
        EnvironmentProfile {
            secret_bindings: BTreeMap::new(),
            id: "test".into(),
            name: "测试环境".into(),
            production: false,
            require_approval: false,
            credentials_file: None,
            require_0600: true,
            vars: BTreeMap::new(),
            connections: Vec::new(),
        },
        EnvironmentProfile {
            secret_bindings: BTreeMap::new(),
            id: "prod".into(),
            name: "正式环境".into(),
            production: true,
            require_approval: false,
            credentials_file: None,
            require_0600: true,
            vars: BTreeMap::new(),
            connections: Vec::new(),
        },
    ]
}

/// Job 节点执行状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// 等待前置依赖满足。
    #[default]
    Pending,
    /// 正在执行。
    Running,
    /// 挂起等待人工审批。
    WaitingApproval,
    /// 全部必需步骤执行通过。
    Passed,
    /// 存在失败步骤。
    Failed,
    /// 因依赖未满足或快速失败而被跳过。
    Skipped,
    /// 被用户主动中止。
    Cancelled,
}

impl JobStatus {
    /// 中文状态标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "待执行",
            Self::Running => "执行中",
            Self::WaitingApproval => "待审批",
            Self::Passed => "已通过",
            Self::Failed => "失败",
            Self::Skipped => "已跳过",
            Self::Cancelled => "已中止",
        }
    }

    /// 是否处于终态。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Passed | Self::Failed | Self::Skipped | Self::Cancelled
        )
    }
}

/// Step 步骤执行状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// 等待执行。
    #[default]
    Pending,
    /// 正在执行。
    Running,
    /// 执行通过。
    Passed,
    /// 执行失败。
    Failed,
    /// 条件不满足、模式跳过或前置失败跳过。
    Skipped,
    /// 被用户中止。
    Cancelled,
}

impl StepStatus {
    /// 中文状态标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "待执行",
            Self::Running => "执行中",
            Self::Passed => "已通过",
            Self::Failed => "失败",
            Self::Skipped => "已跳过",
            Self::Cancelled => "已中止",
        }
    }
}

/// 产物校验与摘要记录。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// 具名产物标识。
    pub name: String,
    /// 本地绝对路径。
    pub path: String,
    /// 字节大小。
    pub bytes: u64,
    /// 向上取整 KiB 大小。
    pub size_kb: u64,
    /// SHA-256 十六进制摘要（单文件）。
    #[serde(default)]
    pub sha256: Option<String>,
    /// MD5 十六进制摘要（按需计算，用于 OTA 上传接口）。
    #[serde(default)]
    pub md5: Option<String>,
}

/// 步骤状态码展示语义色调（供桌面端与 MCP 共享同一套语义来源）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepBadgeTone {
    /// 正常通过。
    Success,
    /// 失败或未达预期。
    Danger,
    /// 告警或中断。
    Warning,
    /// 中性信息（如 HTTP 200 但业务校验失败时避免误导为全绿）。
    Neutral,
}

/// 步骤状态码统一展示描述（严格区分 HTTP 状态码与进程退出码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepCodeBadge {
    /// 展示文本（如 `HTTP 200`、`exit 0`、`业务校验失败`、`无 HTTP 响应`）。
    pub label: String,
    /// 语义色调。
    pub tone: StepBadgeTone,
}

/// HTTP 请求步骤的结构化执行元数据（兼容旧版 `manifest-v2.json` 缺省）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpStepResult {
    /// 实际收到的 HTTP 响应状态码（网络/超时/DNS 失败或预演为 `None`，禁止伪造 `0`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    /// 本次步骤配置的允许 HTTP 状态码列表。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_statuses: Vec<u16>,
    /// 业务 JSON 断言通过条数。
    #[serde(default)]
    pub assertions_passed: usize,
    /// 业务 JSON 断言总条数。
    #[serde(default)]
    pub assertions_total: usize,
    /// 是否已收到可接受的 HTTP 响应但业务校验（JSON 解析 / 断言 / 必需提取）失败。
    #[serde(default)]
    pub business_failed: bool,
    /// 是否发生无 HTTP 响应的传输层错误（超时、连接拒绝、DNS 解析失败等）。
    #[serde(default)]
    pub transport_error: bool,
    /// 脱敏后的警告说明列表（上限截断保留样例，如输出使用环境兜底值、触发就绪重试等）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 本步骤实际发生的警告总条数（不受 `warnings` 列表截断上限影响）。
    #[serde(default)]
    pub total_warnings: usize,
}

/// 单个步骤的运行快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRunRecord {
    /// 旧版没有可信回执，禁止用日志补造。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<super::delivery::DeliveryReceipt>,
    /// HTTP 请求步骤结构化结果（旧记录为空时按 `kind_label` 与 `exit_code` 兼容推导）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpStepResult>,
    /// 步骤 ID。
    pub id: String,
    /// 步骤名称。
    pub name: String,
    /// 步骤类型中文名。
    pub kind_label: String,
    /// 步骤状态。
    #[serde(default)]
    pub status: StepStatus,
    /// 步骤耗时（毫秒）。
    #[serde(default)]
    pub elapsed_ms: u64,
    /// 失败或跳过说明。
    #[serde(default)]
    pub error: Option<String>,
    /// 步骤独立日志文件路径。
    #[serde(default)]
    pub log_path: Option<String>,
    /// 非敏感输出键值对（绝不包含 `secret: true` 提取值）。
    #[serde(default)]
    pub outputs_public: BTreeMap<String, String>,
    /// 命令或远端脚本进程退出码（新 HTTP 运行不再写入 HTTP 状态码）。
    #[serde(default)]
    pub exit_code: Option<i32>,
}

impl StepRunRecord {
    /// 判断本步骤是否为 HTTP 请求步骤（兼容旧记录的 `kind_label`）。
    pub fn is_http_request(&self) -> bool {
        self.http.is_some() || self.kind_label == "HTTP 请求"
    }

    /// 返回步骤的有效 HTTP 响应状态码。
    ///
    /// 若存在结构化 `http` 字段则严格信任 `http.http_status`；仅旧记录缺省时兼容读取
    /// `100..600` 范围内的历史 `exit_code`，不会把 `0` 或非 HTTP 值伪造为 HTTP 状态码。
    pub fn effective_http_status(&self) -> Option<u16> {
        if let Some(ref h) = self.http {
            return h.http_status;
        }
        if self.is_http_request()
            && let Some(code) = self.exit_code
            && (100..600).contains(&code)
        {
            return u16::try_from(code).ok();
        }
        None
    }

    /// 返回本步骤累计告警数（合并 SSH 交付告警与 HTTP 步骤告警，不受列表截断影响）。
    pub fn warning_count(&self) -> usize {
        self.delivery.as_ref().map_or(0, |d| d.warnings.len())
            + self
                .http
                .as_ref()
                .map_or(0, |h| h.total_warnings.max(h.warnings.len()))
    }

    /// 返回本步骤的状态码语义徽章列表（HTTP 与 Shell/SSH 退出码严格分离，不依赖日志反推）。
    pub fn code_badges(&self) -> Vec<StepCodeBadge> {
        if self.is_http_request() {
            if let Some(ref h) = self.http {
                if h.transport_error {
                    if self.status == StepStatus::Cancelled {
                        return Vec::new();
                    }
                    return vec![StepCodeBadge {
                        label: "无 HTTP 响应".into(),
                        tone: StepBadgeTone::Danger,
                    }];
                }
                let Some(code) = h.http_status else {
                    return Vec::new();
                };
                if h.business_failed {
                    return vec![
                        StepCodeBadge {
                            label: format!("HTTP {code}"),
                            tone: StepBadgeTone::Neutral,
                        },
                        StepCodeBadge {
                            label: "业务校验失败".into(),
                            tone: StepBadgeTone::Danger,
                        },
                    ];
                }
                let tone = if self.status == StepStatus::Passed {
                    StepBadgeTone::Success
                } else if !h.expected_statuses.is_empty() && !h.expected_statuses.contains(&code) {
                    StepBadgeTone::Danger
                } else if self.status == StepStatus::Cancelled {
                    StepBadgeTone::Warning
                } else {
                    StepBadgeTone::Danger
                };
                return vec![StepCodeBadge {
                    label: format!("HTTP {code}"),
                    tone,
                }];
            }
            let Some(code) = self.effective_http_status() else {
                return Vec::new();
            };
            let tone = match self.status {
                StepStatus::Passed => StepBadgeTone::Success,
                StepStatus::Failed => StepBadgeTone::Danger,
                StepStatus::Skipped | StepStatus::Cancelled => StepBadgeTone::Warning,
                StepStatus::Pending | StepStatus::Running => StepBadgeTone::Neutral,
            };
            return vec![StepCodeBadge {
                label: format!("HTTP {code}"),
                tone,
            }];
        }
        let Some(code) = self.exit_code else {
            return Vec::new();
        };
        vec![StepCodeBadge {
            label: format!("exit {code}"),
            tone: if code == 0 {
                StepBadgeTone::Success
            } else {
                StepBadgeTone::Danger
            },
        }]
    }
}

/// 单个 DAG 节点的运行快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRunRecord {
    /// 节点 ID。
    pub id: String,
    /// 节点名称。
    pub name: String,
    /// 绑定的仓库相对路径（无仓节点为空串）。
    #[serde(default)]
    pub repo_rel: String,
    /// 源码来源展示标签。
    #[serde(default)]
    pub source_label: String,
    /// 实际构建分支。
    #[serde(default)]
    pub branch: String,
    /// 实际 HEAD 提交 OID。
    #[serde(default)]
    pub commit_oid: String,
    /// 是否存在未提交变更。
    #[serde(default)]
    pub dirty: bool,
    /// 节点聚合状态。
    #[serde(default)]
    pub status: JobStatus,
    /// 节点总耗时（毫秒）。
    #[serde(default)]
    pub elapsed_ms: u64,
    /// 失败或跳过原因。
    #[serde(default)]
    pub error: Option<String>,
    /// 触发失败的具体步骤 ID。
    #[serde(default)]
    pub failed_step_id: Option<String>,
    /// 是否命中构建缓存。
    #[serde(default)]
    pub cache_hit: bool,
    /// 节点聚合日志文件路径。
    #[serde(default)]
    pub log_path: Option<String>,
    /// 本节点已验证产出的具名制品集合。
    #[serde(default)]
    pub artifacts: Vec<ArtifactRecord>,
    /// 逐步骤执行明细。
    #[serde(default)]
    pub steps: Vec<StepRunRecord>,
    /// 节点公开输出键值对。
    #[serde(default)]
    pub outputs_public: BTreeMap<String, String>,
    /// 基准开发分支提交 OID（对比线上用）。
    #[serde(default)]
    pub base_dev_oid: Option<String>,
    /// 临时发布分支名。
    #[serde(default)]
    pub release_branch: Option<String>,
    /// 挑提交包含列表。
    #[serde(default)]
    pub included_commits: Vec<String>,
    /// 挑提交剔除列表。
    #[serde(default)]
    pub dropped_commits: Vec<String>,
}

/// 一次 v2 流水线运行的完整持久化记录。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecordV2 {
    /// 最近一轮已通过节点及恢复链。
    #[serde(default)]
    pub origin: super::delivery::RunOrigin,
    /// 结构版本（固定 `2`）。
    #[serde(default = "default_schema_v2")]
    pub schema_version: u32,
    /// 运行 ID。
    pub run_id: String,
    /// 流水线 ID。
    pub pipeline_id: String,
    /// 流水线名称。
    pub pipeline_name: String,
    /// 开始时间文本。
    pub started_at: String,
    /// 环境 ID。
    pub env_id: String,
    /// 环境名称。
    pub env_name: String,
    /// 运行模式键名（`dry_run` / `build_only` / `deploy_only` / `build_and_deploy`）。
    pub mode_key: String,
    /// 运行模式中文名。
    pub mode_label: String,
    /// 是否全部目标节点通过。
    pub passed: bool,
    /// 是否被用户中止。
    pub cancelled: bool,
    /// 节点运行记录集合。
    #[serde(default)]
    pub jobs: Vec<JobRunRecord>,
    /// 总日志尾部（最多 1000 行，已脱敏）。
    #[serde(default)]
    pub log_tail: Vec<String>,
    /// 日志根目录路径。
    #[serde(default)]
    pub log_dir: Option<String>,
    /// 总日志 `run.log` 路径。
    #[serde(default)]
    pub run_log_path: Option<String>,
    /// 产物根目录路径。
    #[serde(default)]
    pub artifact_dir: Option<String>,
}

/// 后台 DAG 调度器推送给界面的增量事件。
#[derive(Clone, Debug)]
pub enum CicdRunEventV2 {
    /// 追加一行总日志（已脱敏）。
    Log(String),
    /// 某节点聚合状态更新。
    Job(Box<JobRunRecord>),
    /// 某节点内单步状态更新。
    Step {
        /// 所属节点 ID。
        job_id: String,
        /// 步骤运行快照。
        step: Box<StepRunRecord>,
    },
}
