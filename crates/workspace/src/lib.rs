//! 本地只读扫描与新版登记。业务目录仅用于检查直属候选和白名单证据。

pub mod ai_agent;
pub mod cicd;
pub mod external;
pub mod facade;
mod history;
pub mod presets;
mod registry;
pub mod repo_ops;
pub mod watcher;
pub use ai_agent::{
    AiAgentKind, AiAgentProfile, AiAgentsConfig, CommitPromptOptions, CommitTemplate,
    DiffRiskFinding, DiffRiskReport, RiskSeverity, build_commit_prompt,
    build_commit_prompt_with_options, build_risk_check_prompt, default_commit_prompt,
    detect_installed_cli_agents, import_agents_from_local_cli_configs, infer_cli_agent_from_path,
    invalidate_cli_agents_cache, invoke_ai_agent, invoke_ai_agent_streaming, make_agent_id,
    merge_available_agents, parse_risk_report, resolve_default_agent,
};
pub use cicd::{
    BashScriptConfigSuggestion, BashScriptFlag, BashScriptRole, BashScriptRunResult,
    BashScriptTemplate, CdToolOverrides, CicdEvent, CicdResources, CicdRunContext, CicdRunMode,
    CicdRunRecord, CicdSource, CicdTargetConfig, CicdTargetRequest, CicdToolchainConfig,
    CicdWorkspaceConfig, ConfigExtractSummary, DeployEnv, DeployStage, DeployedVersionInfo,
    DetectedTool, DirtyBranchPolicy, EnvServerCredentials, EnvServerPreview, ExecutionWave,
    MiseTaskInfo, MiseTasksSnapshot, ParsedBashScript, PipelinePlan, ReleaseCheckoutStrategy,
    RemoteOpKind, RemoteOpsTemplates, RemoteStagingGuard, RepoLockEntry, SecretScrubber,
    ServerSshConfig, SshAuthMode, TargetRunRecord, TargetStage, ToolchainStatus, UploadItem,
    build_effective_toolchain_env, build_effective_toolchain_env_for_dir, check_conf_0600,
    compare_target_with_deployed, create_bash_script_from_template, deploy_remote_target,
    deploy_remote_target_with_tail, describe_remote_failure, detect_toolchains,
    discover_bash_deploy_scripts, discover_mise_tasks, effective_deploy_stage,
    execute_external_bash_script, execute_external_bash_script_with_toolchain, execute_mise_task,
    execute_remote_op, extract_cicd_config_from_deploy_dir, fix_conf_0600, format_bytes,
    format_plan_waves_summary, generate_mise_pipeline_toml, infer_latest_deployed_version,
    install_tool_with_mise, load_env_from_conf, normalize_conf_prefix, parse_bash_deploy_script,
    parse_repos_lock_file, preflight_remote_server, read_bash_script_content, read_conf_tool_bins,
    read_external_conf, read_log_tail_lines, reconcile_cicd_targets, resolve_build_plan,
    resolve_deploy_plan, resolve_env_server_preview, resolve_executable_in_path,
    resolve_remote_dest_path, resolve_shell_env_var, safe_output_badge_value,
    save_bash_script_content, seed_cicd_targets, shell_quote, suggest_config_from_bash_script,
    sync_env_to_conf, upload_artifacts_parallel, upsert_conf_entries,
    v2::{
        CicdRunContextV2, JobSourceBinding, JobTemplateKind, build_job_from_template,
        build_wgt_split_steps, execute_pipeline_run, extract_v2_from_deploy_dir, migrate_v1_to_v2,
        project_run_v1_to_v2, project_run_v2_to_v1, project_v2_to_v1, reconcile_v2_config,
        seed_v2_config,
    },
    validate_mise_task_name, validate_posix_remote_path, validate_server_ssh_config,
    wait_for_http_health,
};
pub use external::{
    ExternalApp, ExternalAppKind, ExternalAppsConfig, ResolvedOpeners, detect_installed_apps,
    infer_app_from_path, invalidate_installed_apps_cache, launch_external_app,
    launch_external_file, make_custom_app_id, merge_available_apps, open_file_in_text_editor,
    open_file_with_system_default, resolve_repo_openers, resolve_repo_openers_with_global,
    reveal_in_file_manager,
};
use gitspace_application::RuleReader;
use gitspace_application::{Catalog, WorkspaceReader};
use gitspace_domain::discovery::RuleSource;
use gitspace_domain::{
    DirectoryIdentity, Observation, Preview, Repository, RepositoryState,
    discovery::{DiscoveryConfig, Evidence, MANIFESTS, NODE_MANAGERS, RULE_FILES},
};
pub use gitspace_git::CancelToken;
pub use gitspace_git::actions::{
    OperationAction, OperationCapabilities, commit_msg_editor, operation_capabilities,
    operation_capabilities_for_kind, resolve_git_dir, sequence_editor,
};
pub use gitspace_git::cicd::{
    BranchCompareReport, CommitBrief, CommitCompareItem, CommitDeployStatus, restore_tracked_paths,
};
pub use gitspace_git::history::RepoFilePreview;
pub use history::{
    CheckoutOption, pick_default_checkout, ref_matches_exclusion, resolve_checkout_dir,
};
pub use presets::{GeneratedPreset, PresetProfile, generate_workspace_preset};
pub use registry::actions::{
    ActionPlan, ActionPlanOptions, ActionRecord, ConflictThreeWay, MigrateWorktreeResult,
    QuickIndexOp, QuickIndexResult,
};
pub use registry::documents::{
    DocumentWatch, FileStamp, HandoffDigest, IndexStats, LocalVault, RequirementArtifacts, Shelf,
    VaultPlan, VaultStatus, format_handoff_markdown, inspect_requirement_dir_artifacts,
};
pub use registry::handoff::HandoffCompactV2Request;
pub use registry::mcp;
pub use registry::remote::Invocation;
pub use registry::review::ReviewWatch;
pub use registry::trees::{SeedSyncReport, validation_policy_for_workspace};
pub use registry::{
    AnnotationSyncState, AppPrefsConfig, AppearanceConfig, DocSettingsDraft, DocumentsPrefs,
    GitGlobalPrefs, GitLineAnnotation, LocalRegistry, McpPrefs, OpsPrefs, SavedBgSession,
    ShellPrefs, TerminalPrefs, WindowTabs, WorkPrefs, WorkspaceRefreshSignal, WorkspaceUiState,
    format_now_hms,
};
pub use registry::{is_valid_theme_id, normalize_theme_id, read_regular_file, write_atomic_json};
pub use repo_ops::{
    CommandOrigin, CommandOrigins, LiveLogBuffer, LiveStdinHandle, RepoCommand, RepoCommandOutput,
    apply_command_origins, apply_repo_command_order, assemble_repo_commands,
    collect_descendant_tree, normalize_repo_command_spec, normalize_repo_command_spec_with_policy,
    parse_diagnostic_locations, run_repo_command_blocking,
    run_repo_command_blocking_with_allowlist, run_repo_command_blocking_with_policy,
    run_repo_command_streaming, run_repo_command_with_stdin,
    run_repo_command_with_stdin_and_allowlist, run_repo_command_with_stdin_and_policy,
    run_shell_command_streaming, run_shell_command_with_stdin, upsert_repo_command_policy,
};
use serde::Deserialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
};
pub use watcher::{DirChangeWatcher, DirtySignals, WorkspaceAnchorWatcher};

/// 每次请求独立，保留当时的切换索引和协作式取消句柄。
#[derive(Clone)]
pub struct LocalWorkspace {
    registry: LocalRegistry,
    catalog: Catalog,
    cancel: CancelToken,
}

impl LocalWorkspace {
    /// 无磁盘副作用，实际配置在后台扫描时才读。
    pub fn new(registry: LocalRegistry, catalog: Catalog) -> Self {
        Self::with_cancel(registry, catalog, CancelToken::new())
    }

    /// 携带外部取消令牌，用于可中断的只读查询与后台 Git 读取。
    pub fn with_cancel(registry: LocalRegistry, catalog: Catalog, cancel: CancelToken) -> Self {
        Self {
            registry,
            catalog,
            cancel,
        }
    }

    /// 获取当前请求关联的取消令牌。
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// 已运行的本地查询结束后不再探测后续目录，并尝试终止只读 Git 子进程。
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// 取消与空工作区明确区分。
    fn check_cancelled(&self) -> io::Result<()> {
        self.cancel.check()
    }
}

impl WorkspaceReader for LocalWorkspace {
    /// 固定模板只按当前登记、创建凭据与物理身份复用。
    fn owns_template(
        &self,
        primary: &gitspace_domain::CheckoutIdentity,
        path: &Path,
        branch: &str,
    ) -> io::Result<bool> {
        self.fixed_template(primary, path, branch)
    }
    /// 根有独立仓也要继续找子仓；根是旧挂载时只报标记，不进入其业务目录。
    fn inspect(&self, root: &Path) -> io::Result<Preview> {
        self.check_cancelled()?;
        let root = identity(root)?;
        let config = self.registry.discovery(&self.catalog, &root.path)?;
        let exclude = config.exclusions();
        if let Some(reason) = exclude.conflict {
            return Err(io::Error::other(reason));
        }
        let first = observe(&root.path, Path::new("."), &config);
        // 根仓本身损坏也应继续探测独立子仓，间接挂载和特殊标记仍需停止。
        let inspect_children = match &first.state {
            RepositoryState::Directory | RepositoryState::Independent(_) => true,
            RepositoryState::Unavailable(_) => root
                .path
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir()),
            _ => false,
        };
        let mut entries = vec![first];
        if inspect_children {
            let mut dirs_to_probe: Vec<std::ffi::OsString> = Vec::new();
            for child in fs::read_dir(&root.path)? {
                self.check_cancelled()?;
                let child = child?;
                let name = child.file_name();
                if name.as_encoded_bytes().starts_with(b".")
                    || exclude
                        .values
                        .iter()
                        .any(|skip| name == std::ffi::OsStr::new(skip))
                {
                    continue;
                }
                match child.file_type() {
                    Ok(kind) if kind.is_dir() => dirs_to_probe.push(name),
                    Ok(_) => {}
                    Err(e) => entries.push(Observation {
                        relative_path: name.into(),
                        state: RepositoryState::Unavailable(e.to_string()),
                    }),
                }
            }
            // 按最多 3 线程有界并行探测直属子仓，匹配 16GB 内存预算并缩短多仓扫描延迟。
            if dirs_to_probe.len() <= 1 {
                for name in dirs_to_probe {
                    entries.push(observe(&root.path, Path::new(&name), &config));
                }
            } else {
                for chunk in dirs_to_probe.chunks(3) {
                    self.check_cancelled()?;
                    let probed = std::thread::scope(|scope| {
                        let handles: Vec<_> = chunk
                            .iter()
                            .map(|name| {
                                let root_p = &root.path;
                                let cfg = &config;
                                scope.spawn(move || observe(root_p, Path::new(name), cfg))
                            })
                            .collect();
                        handles
                            .into_iter()
                            .filter_map(|h| h.join().ok())
                            .collect::<Vec<_>>()
                    });
                    entries.extend(probed);
                }
            }
        }
        self.check_cancelled()?;
        Ok(Preview {
            root,
            entries,
            config,
        })
    }

    /// 仅探测指定相对路径的仓库集合，避开工作区内其他兄弟仓的扫描开销。
    fn inspect_selected(&self, root: &Path, selected: &[PathBuf]) -> io::Result<Preview> {
        self.check_cancelled()?;
        let root = identity(root)?;
        let config = self.registry.discovery(&self.catalog, &root.path)?;
        let exclude = config.exclusions();
        if let Some(reason) = exclude.conflict {
            return Err(io::Error::other(reason));
        }
        let mut entries = Vec::with_capacity(selected.len());
        let mut seen = std::collections::BTreeSet::new();
        for rel in selected {
            self.check_cancelled()?;
            if !seen.insert(rel.clone()) {
                continue;
            }
            if rel == Path::new(".") {
                entries.push(observe(&root.path, Path::new("."), &config));
                continue;
            }
            let mut comps = rel.components();
            let (Some(std::path::Component::Normal(name)), None) = (comps.next(), comps.next())
            else {
                continue;
            };
            if name.as_encoded_bytes().starts_with(b".")
                || exclude
                    .values
                    .iter()
                    .any(|skip| name == std::ffi::OsStr::new(skip))
            {
                continue;
            }
            let full = root.path.join(rel);
            match fs::symlink_metadata(&full) {
                Ok(meta) if meta.is_dir() => entries.push(observe(&root.path, rel, &config)),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => entries.push(Observation {
                    relative_path: rel.clone(),
                    state: RepositoryState::Unavailable(e.to_string()),
                }),
            }
        }
        self.check_cancelled()?;
        Ok(Preview {
            root,
            entries,
            config,
        })
    }
}

impl RuleReader for LocalWorkspace {
    /// 原文仅供用户在当前窗口查看。只读 UTF-8 常规文件，不执行 Markdown 或链接。
    fn read_rule(
        &self,
        root: &DirectoryIdentity,
        common: &DirectoryIdentity,
        source: &RuleSource,
    ) -> io::Result<String> {
        let path = root.path.join(&source.path);
        let verify = || -> io::Result<()> {
            if !common.path.starts_with(&root.path)
                || identity(&root.path)? != *root
                || identity(&common.path)? != *common
                || path.canonicalize()? != path
                || !path.starts_with(&root.path)
                || !(path.parent() == Some(&root.path) || path.parent() == common.path.parent())
            {
                return Err(io::Error::other("工作区或仓身份变化，请重新扫描"));
            }
            let name = source
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if !RULE_FILES.contains(&name)
                || !matches!(probe(&path)?,FileEvidence::Rule(bytes,modified) if bytes==source.bytes && modified==source.modified)
            {
                return Err(io::Error::other("规则来源或版本已变化，请重新扫描"));
            }
            Ok(())
        };
        verify()?;
        let bytes = registry::read_regular(&path, 128 * 1024)?;
        verify()?;
        String::from_utf8(bytes).map_err(|_| io::Error::other("规则原文不是 UTF-8，仅显示来源"))
    }
}

/// 使用规范目录、文件号及可用的创建时间核对同路径替换。
fn identity(path: &Path) -> io::Result<DirectoryIdentity> {
    let path = path.canonicalize()?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::other("无法验证目录，请检查权限与挂载卷"));
    }
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let inode = 0;
    Ok(DirectoryIdentity {
        path,
        inode,
        created: meta.created().ok(),
    })
}

/// 仅区分标记类型，不读取 .git 指针内容。
enum GitMarker {
    Directory,
    Pointer,
    Special,
}

/// 检查精确位置，特殊文件、软链及间接注册不调用 Git。
fn observe(root: &Path, relative: &Path, config: &DiscoveryConfig) -> Observation {
    let path = root.join(relative);
    let marker = fs::symlink_metadata(path.join(".git")).map(|meta| {
        if meta.is_dir() {
            GitMarker::Directory
        } else if meta.is_file() {
            GitMarker::Pointer
        } else {
            GitMarker::Special
        }
    });
    let state = classify(marker, || {
        let canonical = path.canonicalize()?;
        if canonical != path || relative.to_str().is_none() {
            return Err(io::Error::other(
                "路径越界、发生变化或无法按 UTF-8 无损保存",
            ));
        }
        // 带 commondir 的目录可能是搬入的私有 Git 目录，不读取其重定向目标。
        let git_dir = path.join(".git");
        match git_dir.join("commondir").symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(io::Error::other("间接公共目录，无法作为主仓登记")),
        }
        let before = identity(&git_dir)?;
        if before.path != git_dir {
            return Err(io::Error::other("Git 目录超出选定位置"));
        }
        let git = gitspace_git::inspect(&canonical)?;
        let common = identity(&git.common_dir)?;
        if common != before || git.main.canonicalize()? != canonical {
            return Err(io::Error::other("公共目录或主检出位置不符，无法登记"));
        }
        let evidence = discover(root, relative, config, probe);
        Ok(Repository {
            common,
            git_dir: before.path,
            head: git.head,
            oid: git.oid,
            remotes: git.remotes,
            occupied: git.occupied,
            evidence,
        })
    });
    Observation {
        relative_path: relative.to_owned(),
        state,
    }
}

/// 没有 Git 标记、间接标记及读取失败在界面上分别展示。
fn classify(
    marker: io::Result<GitMarker>,
    read: impl FnOnce() -> io::Result<Repository>,
) -> RepositoryState {
    match marker {
        Ok(GitMarker::Directory) => match read() {
            Ok(repo) => RepositoryState::Independent(Box::new(repo)),
            Err(error) => RepositoryState::Unavailable(error.to_string()),
        },
        Ok(GitMarker::Pointer) => RepositoryState::Indirect,
        Ok(GitMarker::Special) => {
            RepositoryState::Unavailable("跳过符号链接或特殊 Git 标记".into())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => RepositoryState::Directory,
        Err(error) => RepositoryState::Unavailable(error.to_string()),
    }
}

/// 元数据存在与包管理器声明必须分开，不能把未声明理解为默认 npm。
enum FileEvidence {
    Missing,
    Present,
    Rule(u64, Option<std::time::SystemTime>),
    Manager(String),
}

/// 忽略脚本、环境、依赖地址和其他包清单字段。
#[derive(Deserialize)]
struct Package {
    #[serde(rename = "packageManager")]
    package_manager: Option<String>,
}

/// 除 package.json 外只查精确白名单文件的元信息。禁止沿文件链接进入旧资料。
fn probe(path: &Path) -> io::Result<FileEvidence> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if !RULE_FILES.contains(&name) && !MANIFESTS.contains(&name) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "非预览白名单",
        ));
    }
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(FileEvidence::Missing),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_file() => return Err(io::Error::other("跳过非普通文件")),
        Ok(meta) if RULE_FILES.contains(&name) => {
            return Ok(FileEvidence::Rule(meta.len(), meta.modified().ok()));
        }
        _ => {}
    }
    if name == "package.json" {
        let bytes = registry::read_regular(path, 1024 * 1024)?;
        let package: Package =
            serde_json::from_slice(&bytes).map_err(|_| io::Error::other("包清单格式异常"))?;
        if let Some(declaration) = package.package_manager {
            let manager = declaration.split('@').next().unwrap_or_default();
            if manager.is_empty()
                || manager.len() > 40
                || !manager
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                return Err(io::Error::other("无法核实 packageManager 声明"));
            }
            return Ok(FileEvidence::Manager(manager.into()));
        }
    }
    Ok(FileEvidence::Present)
}

/// 读取范围由适配器白名单决定，用户提供方仅消费事实，不能请求更多文件。
fn discover(
    root: &Path,
    relative: &Path,
    config: &DiscoveryConfig,
    mut inspect: impl FnMut(&Path) -> io::Result<FileEvidence>,
) -> Evidence {
    let mut evidence = Evidence::default();
    let mut paths = Vec::<PathBuf>::new();
    for name in RULE_FILES {
        paths.push(name.into());
        if relative != Path::new(".") {
            paths.push(relative.join(name));
        }
    }
    paths.extend(MANIFESTS.iter().map(|file| relative.join(file)));
    for path in paths {
        let file = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        match inspect(&root.join(&path)) {
            Ok(FileEvidence::Missing) => continue,
            Ok(FileEvidence::Rule(bytes, modified)) => {
                evidence.rules.push(RuleSource {
                    path,
                    bytes,
                    modified,
                });
                continue;
            }
            Ok(FileEvidence::Present) => {}
            Ok(FileEvidence::Manager(manager)) => {
                evidence
                    .features
                    .insert(format!("packageManager={manager}"));
                if !NODE_MANAGERS.contains(&manager.as_str()) {
                    evidence
                        .warnings
                        .push(format!("尚未识别声明的包管理器 · {manager}"));
                }
            }
            Err(e) => {
                evidence.warnings.push(format!("{} · {e}", path.display()));
                continue;
            }
        }
        evidence.features.insert(file.into());
    }
    evidence.fields = config.tools(&relative.to_string_lossy(), None, &evidence.features);
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 根规则可以人工查看，不执行正文。换文件、跨仓来源与脚本均拒绝。
    #[test]
    fn verifies_rule_scope_and_version() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = identity(temp.path())?;
        let repo = root.path.join("web/.git");
        fs::create_dir_all(&repo)?;
        let common = identity(&repo)?;
        let reader = LocalWorkspace::new(
            LocalRegistry::at(root.path.join("private")),
            Catalog::default(),
        );
        let file = root.path.join("AGENTS.md");
        fs::write(&file, "web 已停用，请人工核对")?;
        let evidence = discover(
            &root.path,
            Path::new("web"),
            &DiscoveryConfig::default(),
            probe,
        );
        let source = &evidence.rules[0];
        assert_eq!(
            reader.read_rule(&root, &common, source)?,
            "web 已停用，请人工核对"
        );
        fs::write(&file, "规则已修订")?;
        assert!(reader.read_rule(&root, &common, source).is_err());
        for name in ["other/AGENTS.md", "web/install.sh"] {
            let path = root.path.join(name);
            fs::create_dir_all(path.parent().unwrap_or(&root.path))?;
            fs::write(&path, "skip")?;
            let unauthorized = RuleSource {
                path: name.into(),
                bytes: 4,
                modified: path.metadata()?.modified().ok(),
            };
            assert!(reader.read_rule(&root, &common, &unauthorized).is_err());
        }
        Ok(())
    }

    /// 间接、普通、特殊与权限错误都不得启动 Git 或访问父仓。
    #[test]
    fn no_git_for_unverified_markers() {
        let no_git = || unreachable!("不可调用 Git");
        assert_eq!(
            classify(Ok(GitMarker::Pointer), no_git),
            RepositoryState::Indirect
        );
        assert_eq!(
            classify(Err(io::ErrorKind::NotFound.into()), no_git),
            RepositoryState::Directory
        );
        assert!(matches!(
            classify(Ok(GitMarker::Special), no_git),
            RepositoryState::Unavailable(_)
        ));
        assert!(matches!(
            classify(Err(io::ErrorKind::PermissionDenied.into()), no_git),
            RepositoryState::Unavailable(_)
        ));
    }

    /// 记录真实发现函数请求的所有路径，旧数据和脚本从未进入读取集合。
    #[test]
    fn discovery_is_allowlisted_and_explains_conflicts() {
        let mut touched = Vec::new();
        let evidence = discover(
            Path::new("/客户"),
            Path::new("web"),
            &DiscoveryConfig::default(),
            |path| {
                touched.push(path.to_owned());
                Ok(match path.file_name().and_then(|value| value.to_str()) {
                    Some("package.json") => FileEvidence::Manager("npm".into()),
                    Some("AGENTS.md") => FileEvidence::Rule(14, None),
                    Some("pnpm-lock.yaml") => FileEvidence::Present,
                    _ => FileEvidence::Missing,
                })
            },
        );
        assert_eq!(
            evidence
                .rules
                .iter()
                .map(|r| r.path.as_path())
                .collect::<Vec<_>>(),
            [Path::new("AGENTS.md"), Path::new("web/AGENTS.md")]
        );
        assert!(evidence.fields["tool.node"].conflict.is_some());
        assert_eq!(touched.len(), 2 * RULE_FILES.len() + MANIFESTS.len());
        for old in [
            "praxis.toml",
            "knowledge",
            "需求",
            "old.db",
            ".env",
            "install.sh",
            ".gitspace",
            "postinstall",
        ] {
            assert!(!touched.iter().any(|p| p.ends_with(old)));
            assert_eq!(
                probe(Path::new(old)).err().map(|e| e.kind()),
                Some(io::ErrorKind::PermissionDenied)
            );
        }
    }

    /// 链接与脚本字段不成为证据，也不读取脚本目标。
    #[test]
    fn reads_only_package_manager() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("package.json");
        fs::write(
            &file,
            r#"{"packageManager":"pnpm@10","scripts":{"postinstall":"never"}}"#,
        )?;
        assert!(matches!(probe(&file)?,FileEvidence::Manager(value) if value=="pnpm"));
        #[cfg(unix)]
        {
            let link = dir.path().join("AGENTS.md");
            std::os::unix::fs::symlink(&file, &link)?;
            assert!(probe(&link).is_err());
        }
        Ok(())
    }

    /// 空目录、缓存、隐藏目录、普通子目录、间接挂载以及取消均无需真实仓库。
    #[test]
    fn excludes_hidden_dependencies_and_pointer_contents() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let registry = LocalRegistry::at(temp.path().join("private"));
        let reader = LocalWorkspace::new(registry.clone(), Catalog::default());
        for name in [".hidden", "node_modules", "普通", "挂载"] {
            fs::create_dir(temp.path().join(name))?;
        }
        fs::write(temp.path().join("挂载/.git"), "gitdir: /old")?;
        let preview = reader.inspect(temp.path())?;
        assert_eq!(preview.entries.len(), 3);
        assert!(
            preview
                .entries
                .iter()
                .any(|r| r.state == RepositoryState::Indirect)
        );
        assert!(!registry.directory().exists());
        reader.cancel();
        assert_eq!(
            reader.inspect(temp.path()).err().map(|e| e.kind()),
            Some(io::ErrorKind::Interrupted)
        );
        Ok(())
    }
}
