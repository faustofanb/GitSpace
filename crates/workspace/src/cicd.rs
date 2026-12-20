//! 通用本地 CI/CD 引擎。支持按仓库独立配置构建与产物、选取主检出/任务工作树
//! 或任意本地分支（临时游离工作树隔离构建）、资源并发预算、预演、制品校验与受控发布。
//! 不读取或持久化任何明文密码，不执行 `git reset`/`git clean` 破坏用户工作区。

use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use gitspace_domain::{WorkspaceKey, discovery::Override, policy::Policy};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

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
}

/// 本地构建并发与内存预算。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdResources {
    /// 并行目标数上限（建议默认 1，适配受限内存环境）。
    #[serde(default = "default_one")]
    pub build_jobs: usize,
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

impl Default for CicdResources {
    /// 返回适配受限内存环境的安全默认资源预算。
    fn default() -> Self {
        Self {
            build_jobs: 1,
            build_workers: 2,
            node_heap_mb: 4096,
            jvm_heap_mb: 2048,
            background_nice: true,
            use_cache: true,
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
}

impl CicdSource {
    /// 简短中文标签。
    pub fn label(&self) -> String {
        match self {
            Self::CurrentCheckout { label, .. } => label.clone(),
            Self::LocalBranch { branch } => format!("本地分支 · {branch}（隔离打包）"),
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
}

impl Default for CicdWorkspaceConfig {
    /// 返回包含测试/正式双环境的通用默认配置。
    fn default() -> Self {
        Self {
            schema_version: 1,
            environments: default_environments(),
            targets: Vec::new(),
            resources: CicdResources::default(),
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
    /// 完整五段式：预检 → 构建打包 → 制品校验 → 受控发布。
    BuildAndDeploy,
}

impl CicdRunMode {
    /// 中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::DryRun => "预演",
            Self::BuildOnly => "仅构建",
            Self::BuildAndDeploy => "构建并发布",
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
    /// 预检源码来源、权限与状态。
    Preflight,
    /// 执行构建与打包命令。
    Building,
    /// 校验产物存在性、非空与归档头。
    Verifying,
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
    /// 源码来源描述（工作树或本地分支）。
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
    /// 所属仓库主检出根目录（用于创建/移除临时游离工作树）。
    pub repo_root: PathBuf,
    /// 选定的源码来源（当前工作树或指定本地分支）。
    pub source: CicdSource,
    /// 是否同时打包/发布附属产物。
    pub include_extra: bool,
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
                Ok(cfg)
            }
            Ok(_) | Err(_) => Ok(CicdWorkspaceConfig::default()),
        }
    }

    /// 原子保存本区 CI/CD 配置。
    pub fn save_cicd_config(
        &self,
        key: WorkspaceKey,
        cfg: &CicdWorkspaceConfig,
    ) -> io::Result<()> {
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
    CicdWorkspaceConfig {
        schema_version: 1,
        environments: envs,
        targets,
        resources,
    }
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
        if let Some(old) = existing.targets.iter().find(|t| t.repo_rel == seed.repo_rel) {
            merged.push(old.clone());
        } else {
            merged.push(seed);
        }
    }
    existing.targets = merged;
    existing
}

/// 根据单个仓库的清单文件推断安全默认构建命令与产物路径。
fn infer_repo_target(rel: &str, root: &Path) -> CicdTargetConfig {
    let key = rel.replace('/', "-");
    let has = |name: &str| root.join(name).exists();
    if has("pom.xml") {
        CicdTargetConfig {
            id: key.clone(),
            label: rel.to_owned(),
            repo_rel: rel.to_owned(),
            enabled: false,
            build_cmd: vec![
                "mvn".into(),
                "-B".into(),
                "clean".into(),
                "package".into(),
                "-Dmaven.compile.fork=true".into(),
                "-Dmaven.test.skip=true".into(),
            ],
            artifact_path: "target/*.jar".into(),
            verify_archive: true,
            extra_label: None,
            extra_enabled: false,
            extra_requires_primary: true,
            extra_build_cmd: Vec::new(),
            extra_artifact_path: String::new(),
            deploy_target_key: key,
            deploy_cmd_override: Vec::new(),
        }
    } else if has("package.json") {
        let is_uniapp = has("pages.config.ts")
            || has("manifest.config.ts")
            || root.join("src/manifest.json").exists();
        let build_cmd = if has("pnpm-lock.yaml") {
            vec!["pnpm".into(), "run".into(), "build".into()]
        } else if has("yarn.lock") {
            vec!["yarn".into(), "build".into()]
        } else {
            vec!["npm".into(), "run".into(), "build".into()]
        };
        let (artifact, extra_label, extra_cmd, extra_art) = if is_uniapp {
            let extra = if has("pnpm-lock.yaml") {
                vec!["pnpm".into(), "run".into(), "build:app-android".into()]
            } else {
                vec!["npm".into(), "run".into(), "build:app-android".into()]
            };
            (
                "dist/build/dist.zip".into(),
                Some("更新包 (WGT)".into()),
                extra,
                "dist/build/app".into(),
            )
        } else {
            ("dist".into(), None, Vec::new(), String::new())
        };
        CicdTargetConfig {
            id: key.clone(),
            label: rel.to_owned(),
            repo_rel: rel.to_owned(),
            enabled: false,
            build_cmd,
            artifact_path: artifact,
            verify_archive: true,
            extra_label,
            extra_enabled: false,
            extra_requires_primary: true,
            extra_build_cmd: extra_cmd,
            extra_artifact_path: extra_art,
            deploy_target_key: key,
            deploy_cmd_override: Vec::new(),
        }
    } else if has("Cargo.toml") {
        CicdTargetConfig {
            id: key.clone(),
            label: rel.to_owned(),
            repo_rel: rel.to_owned(),
            enabled: false,
            build_cmd: vec!["cargo".into(), "build".into(), "--release".into()],
            artifact_path: "target/release".into(),
            verify_archive: false,
            extra_label: None,
            extra_enabled: false,
            extra_requires_primary: true,
            extra_build_cmd: Vec::new(),
            extra_artifact_path: String::new(),
            deploy_target_key: key,
            deploy_cmd_override: Vec::new(),
        }
    } else if has("go.mod") {
        CicdTargetConfig {
            id: key.clone(),
            label: rel.to_owned(),
            repo_rel: rel.to_owned(),
            enabled: false,
            build_cmd: vec!["go".into(), "build".into(), "./...".into()],
            artifact_path: "bin".into(),
            verify_archive: false,
            extra_label: None,
            extra_enabled: false,
            extra_requires_primary: true,
            extra_build_cmd: Vec::new(),
            extra_artifact_path: String::new(),
            deploy_target_key: key,
            deploy_cmd_override: Vec::new(),
        }
    } else {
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
        }
    }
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

/// 格式化 Unix 秒数为简单可读 UTC 时间。
fn now_stamp() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let run_id = format!("run-{secs}");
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

/// 在工作目录下解析相对产物路径（支持末段包含单个 `*` 通配，优先取最新修改项）。
fn resolve_artifact(base: &Path, pattern: &str) -> io::Result<PathBuf> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "未配置产物路径"));
    }
    if !pat.contains('*') {
        let p = if Path::new(pat).is_absolute() {
            PathBuf::from(pat)
        } else {
            base.join(pat)
        };
        if p.exists() {
            return Ok(p);
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("未找到产物 · {pat}"),
        ));
    }
    let rel = Path::new(pat);
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let file_pat = rel
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "无效的产物通配模式"))?;
    let (prefix, suffix) = file_pat
        .split_once('*')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "仅支持末段单个 * 通配"))?;
    let dir = if parent.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(parent)
    };
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(prefix) && name.ends_with(suffix) && name.len() >= prefix.len() + suffix.len() {
            let path = entry.path();
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| modified > *t) {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, p)| p)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("未匹配到产物 · {pat}")))
}

/// 计算文件或目录字节总大小，并按扩展名核验归档魔数（`.zip`/`.jar`/`.wgt`）。
fn verify_artifact(path: &Path, check_archive: bool) -> io::Result<u64> {
    if path.is_file() {
        let len = fs::metadata(path)?.len();
        if len == 0 {
            return Err(io::Error::other(format!("产物文件为空 · {}", path.display())));
        }
        if check_archive {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "zip" | "jar" | "wgt") {
                let mut f = File::open(path)?;
                let mut magic = [0u8; 4];
                let n = f.read(&mut magic)?;
                if n < 4 || magic[0] != b'P' || magic[1] != b'K' {
                    return Err(io::Error::other(format!(
                        "归档完整性校验失败（非有效 ZIP/JAR 头）· {}",
                        path.display()
                    )));
                }
            }
        }
        return Ok(len);
    }
    if path.is_dir() {
        let mut total = 0u64;
        let mut count = 0usize;
        let mut stack = vec![path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    if let Ok(meta) = entry.metadata() {
                        if meta.is_file() {
                            total += meta.len();
                            count += 1;
                        } else if meta.is_dir() {
                            stack.push(entry.path());
                        }
                    }
                }
            }
        }
        if count == 0 {
            return Err(io::Error::other(format!("产物目录为空 · {}", path.display())));
        }
        return Ok(total);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("产物不可读 · {}", path.display()),
    ))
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

/// 受控执行单个外部命令并实时逐行回传输出，支持协作式取消。
fn run_streaming_cmd(
    argv: &[String],
    cwd: &Path,
    resources: &CicdResources,
    is_build: bool,
    cancel: &Arc<AtomicBool>,
    log: &dyn Fn(String),
) -> io::Result<()> {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "命令为空"))?;
    let mut cmd = if is_build && resources.background_nice && cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/nice");
        c.arg("-n").arg("10").arg(prog).args(args);
        c
    } else {
        let mut c = Command::new(prog);
        c.args(args);
        c
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if is_build {
        let existing_node = std::env::var("NODE_OPTIONS").unwrap_or_default();
        let node_opts = if existing_node.contains("max-old-space-size") {
            existing_node
        } else {
            format!("{existing_node} --max-old-space-size={}", resources.node_heap_mb)
                .trim()
                .to_owned()
        };
        let workers = resources.build_workers.clamp(1, 8).to_string();
        cmd.env("NODE_OPTIONS", node_opts)
            .env("UV_THREADPOOL_SIZE", &workers)
            .env("GOMAXPROCS", &workers)
            .env("RAYON_NUM_THREADS", &workers);
        let existing_maven = std::env::var("MAVEN_OPTS").unwrap_or_default();
        if !existing_maven.contains("-Xmx") {
            let maven_opts = format!("{existing_maven} -Xmx{}m", resources.jvm_heap_mb)
                .trim()
                .to_owned();
            cmd.env("MAVEN_OPTS", maven_opts);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动命令「{prog}」· {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let log_buf = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mut handles = Vec::new();
    if let Some(out) = stdout {
        let buf = Arc::clone(&log_buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(mut b) = buf.lock() {
                    b.push(line);
                }
            }
        }));
    }
    if let Some(err) = stderr {
        let buf = Arc::clone(&log_buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut b) = buf.lock() {
                    b.push(line);
                }
            }
        }));
    }
    let mut drained = 0usize;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            for h in handles {
                let _ = h.join();
            }
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
        }
        if let Ok(b) = log_buf.lock() {
            while drained < b.len() {
                log(b[drained].clone());
                drained += 1;
            }
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    };
    for h in handles {
        let _ = h.join();
    }
    if let Ok(b) = log_buf.lock() {
        while drained < b.len() {
            log(b[drained].clone());
            drained += 1;
        }
    }
    if !status.success() {
        return Err(io::Error::other(format!(
            "命令退出码 {}",
            status.code().unwrap_or(-1)
        )));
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

/// 执行五段式本地 CI/CD 流水线（应在后台线程调用）。
/// - Stage 1 预检（并发锁、人工验收保护、外部配置 0600 校验、源码来源与 Git 状态读取）
/// - Stage 2 源准备（当前工作树直接复用 / 任意本地分支创建隔离游离工作树）
/// - Stage 3 构建打包（全部成功才进入发布闸门）
/// - Stage 4 制品校验（存在性、非空与归档魔数）
/// - Stage 5 预演或受控发布（失败即停）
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
    let (run_id, started_at) = now_stamp();
    let logs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let emit_log = |line: String| {
        if let Ok(mut buf) = logs.lock() {
            if buf.len() >= 1000 {
                let drop_n = buf.len() - 999;
                buf.drain(..drop_n);
            }
            buf.push(line.clone());
        }
        on_event(CicdEvent::Log(line));
    };
    let mut records: Vec<TargetRunRecord> = requests
        .iter()
        .map(|r| TargetRunRecord {
            id: r.config.id.clone(),
            repo_rel: r.config.repo_rel.clone(),
            label: r.config.label.clone(),
            source_label: r.source.label(),
            stage: TargetStage::Pending,
            ..Default::default()
        })
        .collect();

    let finish = |records: Vec<TargetRunRecord>, passed: bool, cancelled: bool| -> CicdRunRecord {
        let log_tail = logs.lock().map(|v| v.clone()).unwrap_or_default();
        CicdRunRecord {
            run_id: run_id.clone(),
            started_at: started_at.clone(),
            env_id: env.id.clone(),
            env_name: env.name.clone(),
            mode,
            passed,
            cancelled,
            targets: records,
            log_tail,
        }
    };

    emit_log(format!(
        "=== 开始 {} · 环境「{}」· 目标 {} 个 ===",
        mode.label(),
        env.name,
        requests.len()
    ));

    if mode == CicdRunMode::BuildAndDeploy && manual_protected {
        let msg = "当前处于人工验收保护期，已拦截真实发布（仍可使用预演或仅构建）".to_owned();
        emit_log(format!("[拦截] {msg}"));
        for rec in &mut records {
            rec.stage = TargetStage::Skipped;
            rec.error = Some(msg.clone());
            on_event(CicdEvent::Target(Box::new(rec.clone())));
        }
        return finish(records, false, false);
    }

    let _lock = if mode != CicdRunMode::DryRun {
        match DirLockGuard::acquire(lock_path) {
            Ok(g) => Some(g),
            Err(e) => {
                let msg = e.to_string();
                emit_log(format!("[错误] {msg}"));
                for rec in &mut records {
                    rec.stage = TargetStage::Failed;
                    rec.error = Some(msg.clone());
                    on_event(CicdEvent::Target(Box::new(rec.clone())));
                }
                return finish(records, false, false);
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
        for rec in &mut records {
            rec.stage = TargetStage::Failed;
            rec.error = Some(msg.clone());
            on_event(CicdEvent::Target(Box::new(rec.clone())));
        }
        return finish(records, false, false);
    }

    // 保留本轮所有需要发布的上下文（以及隔离临时工作树守卫）。
    struct Prepared {
        idx: usize,
        work_dir: PathBuf,
        artifact: Option<PathBuf>,
        extra_artifact: Option<PathBuf>,
        _tmp_guard: Option<TempWorktreeGuard>,
    }

    let mut prepared: Vec<Prepared> = Vec::new();
    let mut build_all_ok = true;
    let mut cancelled = false;

    for (idx, req) in requests.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            records[idx].stage = TargetStage::Cancelled;
            records[idx].error = Some("用户中止".into());
            on_event(CicdEvent::Target(Box::new(records[idx].clone())));
            continue;
        }
        let started = Instant::now();
        records[idx].stage = TargetStage::Preflight;
        on_event(CicdEvent::Target(Box::new(records[idx].clone())));

        let (work_dir, tmp_guard) = match &req.source {
            CicdSource::CurrentCheckout { path, label } => {
                emit_log(format!("[{}] 预检来源 · {label} ({})", req.config.repo_rel, path.display()));
                match gitspace_git::head_status(path) {
                    Ok((br, oid, dirty)) => {
                        records[idx].branch = br;
                        records[idx].commit_oid = oid.unwrap_or_default();
                        records[idx].dirty = dirty;
                        if dirty {
                            emit_log(format!(
                                "[{}] 提示：工作树存在未提交改动，按当前磁盘内容打包（不清理、不重置）",
                                req.config.repo_rel
                            ));
                        }
                    }
                    Err(e) => {
                        let msg = format!("读取检出状态失败 · {e}");
                        records[idx].stage = TargetStage::Failed;
                        records[idx].error = Some(msg.clone());
                        records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
                        on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                        emit_log(format!("[{}] 失败：{msg}", req.config.repo_rel));
                        build_all_ok = false;
                        continue;
                    }
                }
                (path.clone(), None)
            }
            CicdSource::LocalBranch { branch } => {
                let tmp_dir = tmp_root.join(&run_id).join(&req.config.id);
                emit_log(format!(
                    "[{}] 为本地分支「{branch}」创建隔离构建工作树…",
                    req.config.repo_rel
                ));
                match gitspace_git::add_detached_worktree(&req.repo_root, &tmp_dir, branch) {
                    Ok(oid) => {
                        records[idx].branch = branch.clone();
                        records[idx].commit_oid = oid;
                        records[idx].dirty = false;
                        let guard = TempWorktreeGuard {
                            repo_root: req.repo_root.clone(),
                            dir: tmp_dir.clone(),
                        };
                        (tmp_dir, Some(guard))
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        records[idx].stage = TargetStage::Failed;
                        records[idx].error = Some(msg.clone());
                        records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
                        on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                        emit_log(format!("[{}] 失败：{msg}", req.config.repo_rel));
                        build_all_ok = false;
                        continue;
                    }
                }
            }
        };

        // Stage 3: 构建打包（DryRun 不运行耗时的编译命令）
        if mode != CicdRunMode::DryRun && !req.config.build_cmd.is_empty() {
            records[idx].stage = TargetStage::Building;
            on_event(CicdEvent::Target(Box::new(records[idx].clone())));
            emit_log(format!(
                "[{}] 执行构建 · {}",
                req.config.repo_rel,
                req.config.build_cmd.join(" ")
            ));
            if let Err(e) = run_streaming_cmd(
                &req.config.build_cmd,
                &work_dir,
                &resources,
                true,
                &cancel,
                &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
            ) {
                let is_int = e.kind() == io::ErrorKind::Interrupted;
                records[idx].stage = if is_int {
                    cancelled = true;
                    TargetStage::Cancelled
                } else {
                    build_all_ok = false;
                    TargetStage::Failed
                };
                records[idx].error = Some(e.to_string());
                records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
                on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                emit_log(format!("[{}] 构建未通过 · {e}", req.config.repo_rel));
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
                    true,
                    &cancel,
                    &|line| emit_log(format!("[{}] {line}", req.config.repo_rel)),
                ) {
                    let is_int = e.kind() == io::ErrorKind::Interrupted;
                    records[idx].stage = if is_int {
                        cancelled = true;
                        TargetStage::Cancelled
                    } else {
                        build_all_ok = false;
                        TargetStage::Failed
                    };
                    records[idx].error = Some(e.to_string());
                    records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
                    on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                    emit_log(format!("[{}] 附属构建未通过 · {e}", req.config.repo_rel));
                    continue;
                }
            }
        }

        // Stage 4: 制品校验
        records[idx].stage = TargetStage::Verifying;
        on_event(CicdEvent::Target(Box::new(records[idx].clone())));
        let mut main_art = None;
        let mut extra_art = None;
        if !req.config.artifact_path.trim().is_empty() {
            match resolve_artifact(&work_dir, &req.config.artifact_path).and_then(|p| {
                let sz = verify_artifact(&p, req.config.verify_archive)?;
                Ok((p, sz))
            }) {
                Ok((p, sz)) => {
                    records[idx].artifact_resolved = Some(p.display().to_string());
                    records[idx].artifact_bytes = Some(sz);
                    emit_log(format!(
                        "[{}] 制品校验通过 · {} ({})",
                        req.config.repo_rel,
                        p.display(),
                        format_bytes(sz)
                    ));
                    main_art = Some(p);
                }
                Err(e) => {
                    if mode == CicdRunMode::DryRun {
                        emit_log(format!(
                            "[{}] 预演提示：{e}（正式构建后将重新生成并校验）",
                            req.config.repo_rel
                        ));
                    } else {
                        records[idx].stage = TargetStage::Failed;
                        records[idx].error = Some(e.to_string());
                        records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
                        on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                        emit_log(format!("[{}] 制品校验失败 · {e}", req.config.repo_rel));
                        build_all_ok = false;
                        continue;
                    }
                }
            }
        }
        if req.include_extra && !req.config.extra_artifact_path.trim().is_empty() {
            match resolve_artifact(&work_dir, &req.config.extra_artifact_path) {
                Ok(p) => {
                    records[idx].extra_artifact_resolved = Some(p.display().to_string());
                    extra_art = Some(p);
                }
                Err(e) => {
                    if mode == CicdRunMode::DryRun {
                        emit_log(format!("[{}] 预演提示：附属产物 · {e}", req.config.repo_rel));
                    } else {
                        records[idx].stage = TargetStage::Failed;
                        records[idx].error = Some(format!("附属产物校验失败 · {e}"));
                        records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
                        on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                        build_all_ok = false;
                        continue;
                    }
                }
            }
        }
        records[idx].elapsed_ms = started.elapsed().as_millis() as u64;
        if mode == CicdRunMode::BuildOnly {
            records[idx].stage = TargetStage::Passed;
            on_event(CicdEvent::Target(Box::new(records[idx].clone())));
        }
        prepared.push(Prepared {
            idx,
            work_dir,
            artifact: main_art,
            extra_artifact: extra_art,
            _tmp_guard: tmp_guard,
        });
    }

    if mode == CicdRunMode::BuildOnly {
        let passed = build_all_ok && !cancelled;
        emit_log(format!(
            "=== 构建阶段结束 · {} ===",
            if passed { "全部通过" } else if cancelled { "已中止" } else { "存在失败目标" }
        ));
        return finish(records, passed, cancelled);
    }

    // 全构建闸门：任一目标构建失败或中止时，不进入任何目标的发布阶段。
    if (!build_all_ok || cancelled) && mode == CicdRunMode::BuildAndDeploy {
        let msg = if cancelled {
            "用户中止，已取消发布阶段"
        } else {
            "存在构建失败目标，已拦截全部发布（可点击「仅重试失败项」）"
        };
        emit_log(format!("[闸门] {msg}"));
        for p in &prepared {
            records[p.idx].stage = TargetStage::Skipped;
            records[p.idx].error = Some(msg.into());
            on_event(CicdEvent::Target(Box::new(records[p.idx].clone())));
        }
        return finish(records, false, cancelled);
    }

    // Stage 5: 预演或受控发布
    let mut deploy_all_ok = build_all_ok;
    let is_dry = mode == CicdRunMode::DryRun;
    for p in &prepared {
        let idx = p.idx;
        let req = &requests[idx];
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            records[idx].stage = TargetStage::Cancelled;
            records[idx].error = Some("用户中止".into());
            on_event(CicdEvent::Target(Box::new(records[idx].clone())));
            continue;
        }
        let cmd_template: Option<Vec<String>> = if !req.config.deploy_cmd_override.is_empty() {
            Some(req.config.deploy_cmd_override.clone())
        } else if let Some(script) = env.deploy_script.as_deref().filter(|s| !s.trim().is_empty()) {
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
                records[idx].stage = TargetStage::Passed;
            } else {
                emit_log(format!(
                    "[{}] 未配置发布脚本，已保留构建制品，请在环境或单仓配置中设置发布入口",
                    req.config.repo_rel
                ));
                records[idx].stage = TargetStage::Skipped;
                records[idx].error = Some("未配置发布脚本".into());
                deploy_all_ok = false;
            }
            on_event(CicdEvent::Target(Box::new(records[idx].clone())));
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
            &records[idx].branch,
            &records[idx].commit_oid,
            is_dry,
        );
        records[idx].stage = TargetStage::Deploying;
        on_event(CicdEvent::Target(Box::new(records[idx].clone())));
        emit_log(format!(
            "[{}] {} · {}",
            req.config.repo_rel,
            if is_dry { "执行预演命令" } else { "执行发布命令" },
            argv.join(" ")
        ));
        let started = Instant::now();
        match run_streaming_cmd(&argv, &p.work_dir, &resources, false, &cancel, &|line| {
            emit_log(format!("[{}] {line}", req.config.repo_rel))
        }) {
            Ok(()) => {
                records[idx].stage = TargetStage::Passed;
                records[idx].elapsed_ms += started.elapsed().as_millis() as u64;
                on_event(CicdEvent::Target(Box::new(records[idx].clone())));
            }
            Err(e) => {
                let is_int = e.kind() == io::ErrorKind::Interrupted;
                records[idx].stage = if is_int {
                    cancelled = true;
                    TargetStage::Cancelled
                } else {
                    deploy_all_ok = false;
                    TargetStage::Failed
                };
                records[idx].error = Some(e.to_string());
                records[idx].elapsed_ms += started.elapsed().as_millis() as u64;
                on_event(CicdEvent::Target(Box::new(records[idx].clone())));
                emit_log(format!("[{}] 发布未通过 · {e}（已停止后续目标）", req.config.repo_rel));
                break;
            }
        }
    }

    // 清理本轮空的临时目录壳子。
    let _ = fs::remove_dir_all(tmp_root.join(&run_id));
    let passed = build_all_ok && deploy_all_ok && !cancelled;
    emit_log(format!(
        "=== {}结束 · {} ===",
        mode.label(),
        if passed { "全部通过" } else if cancelled { "已中止" } else { "存在失败或待处理项" }
    ));
    finish(records, passed, cancelled)
}
