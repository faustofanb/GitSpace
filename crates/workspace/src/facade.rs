//! 跨桌面端与 MCP 复用的工作区复合业务门面（Facade）。
//! 将涉及多模块协作的工作流（AI 提交说明生成、仓库运维命令扫描、Git 扩展元数据装载）
//! 收敛在此处，降低表现层对 `LocalRegistry` / `LocalWorkspace` 内部组合细节的直接耦合。

use crate::{
    ActionRecord, CancelToken, CheckoutOption, CicdRunRecord, CicdWorkspaceConfig,
    CommitPromptOptions, DiffRiskReport, GitLineAnnotation, LocalRegistry, LocalWorkspace,
    ParsedBashScript, RepoCommand, apply_command_origins, apply_repo_command_order,
    assemble_repo_commands, build_commit_prompt_with_options, build_risk_check_prompt,
    discover_bash_deploy_scripts, invoke_ai_agent_streaming, merge_available_agents,
    parse_risk_report, resolve_default_agent,
};
use gitspace_application::{Catalog, Registry};
use gitspace_domain::{CheckoutIdentity, WorkspaceKey};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

/// 单个已登记仓库在运维命令扫描后的复合快照。
#[derive(Clone, Debug)]
pub struct RepoOpsSnapshotEntry {
    /// 仓库相对路径键（策略覆写键）。
    pub rel: String,
    /// 主检出身份（供「在 Git 中查看」联动）。
    pub checkout: CheckoutIdentity,
    /// 可执行目录列表：`[(标签, 绝对路径)]`（主检出 + 全部有效工作树）。
    pub checkouts: Vec<(String, PathBuf)>,
    /// 检出选项完整元数据（含 `is_primary` / `is_template` 标记）。
    pub checkout_options: Vec<CheckoutOption>,
    /// 当前命中的检出下标。
    pub active_co: usize,
    /// 当前仓库生效的 `checkout.default` 规则（若已配置）。
    pub configured_default_checkout: Option<String>,
    /// 已合并自动装配、工作区/单仓覆写、来源标签与用户排序的命令清单。
    pub commands: Vec<RepoCommand>,
    /// 探测到的技术栈特征文件名。
    pub detected: Vec<String>,
}

/// 按显式 Agent ID 或默认配置解析目标 AI Agent。
fn resolve_agent_by_id_or_default(
    cfg: &crate::AiAgentsConfig,
    override_id: Option<&str>,
) -> Option<crate::AiAgentProfile> {
    if let Some(id) = override_id.filter(|s| !s.trim().is_empty())
        && let Some(hit) = merge_available_agents(cfg).into_iter().find(|a| a.id == id)
    {
        return Some(hit);
    }
    resolve_default_agent(cfg)
}

/// 统一执行「读取 AI 配置 → 解析默认 Agent → 构建提交提示词 → 调用生成」完整流程。
pub fn generate_ai_commit_message(
    db: &LocalRegistry,
    repo_root: &Path,
    branch: &str,
) -> io::Result<(String, String)> {
    let mut noop = |_chunk: &str| {};
    generate_ai_commit_message_streaming(
        db,
        repo_root,
        branch,
        None,
        &CommitPromptOptions::default(),
        None,
        &mut noop,
    )
}

/// 支持 Agent 覆写、提交模板、微调指令、协作取消与流式增量预览的 AI 提交说明生成门面。
pub fn generate_ai_commit_message_streaming(
    db: &LocalRegistry,
    repo_root: &Path,
    branch: &str,
    agent_id_override: Option<&str>,
    opts: &CommitPromptOptions,
    cancel: Option<&CancelToken>,
    on_chunk: &mut dyn FnMut(&str),
) -> io::Result<(String, String)> {
    let cfg = db.load_ai_agents()?;
    let agent = resolve_agent_by_id_or_default(&cfg, agent_id_override).ok_or_else(|| {
        io::Error::other("未配置可用的 AI Agent，请前往「设置 → 第三方 AI Agent」添加或选择")
    })?;
    let prompt =
        build_commit_prompt_with_options(repo_root, branch, &cfg.commit_prompt, opts, cancel)?;
    let generated = invoke_ai_agent_streaming(&agent, &prompt, repo_root, cancel, on_chunk)?;
    Ok((agent.name, generated))
}

/// 决策 4A：显式按需执行提交前已暂存 Diff 风险自检（仅读取已脱敏暂存 Diff，绝不自动提交或推送）。
pub fn run_pre_commit_diff_risk_check(
    db: &LocalRegistry,
    repo_root: &Path,
    branch: &str,
    agent_id_override: Option<&str>,
    cancel: Option<&CancelToken>,
) -> io::Result<DiffRiskReport> {
    let cfg = db.load_ai_agents()?;
    let agent = resolve_agent_by_id_or_default(&cfg, agent_id_override).ok_or_else(|| {
        io::Error::other("未配置可用的 AI Agent，请前往「设置 → 第三方 AI Agent」添加或选择")
    })?;
    let (prompt, checked_files) = build_risk_check_prompt(repo_root, branch, cancel)?;
    let mut noop = |_chunk: &str| {};
    let raw = invoke_ai_agent_streaming(&agent, &prompt, repo_root, cancel, &mut noop)?;
    Ok(parse_risk_report(agent.name, &raw, checked_files))
}

/// 统一扫描工作区全部已登记仓库的检出目录、命令装配、来源标记与持久化排序。
pub fn scan_repo_ops_workspace(
    db: &LocalRegistry,
    catalog: &Catalog,
    key: WorkspaceKey,
    preferred_rel: Option<&str>,
    preferred_checkout: Option<&Path>,
) -> io::Result<(Vec<RepoOpsSnapshotEntry>, usize)> {
    let entry = catalog.find(key)?;
    let profile = db.read(entry)?;
    // 仅命令使用可编辑草稿。检出位置和模板仍由已审批策略决定。
    let command_policy = crate::repo_ops::read_ops_policy(db, key)?;
    let policy = db.load_active_policy_checked(key)?;
    let global_layer = db.load_global_policy_layer().ok();
    let ui_state = db.load_ui_state(key).unwrap_or_default();
    let origins = db.load_command_origins(key)?;
    let metas = db.load_command_metas(key)?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());
    let canon_want = preferred_checkout.and_then(|p| p.canonicalize().ok());
    let mut repos = Vec::with_capacity(profile.repositories.len());
    for chunk in profile.repositories.chunks(3) {
        let chunk_results: Vec<RepoOpsSnapshotEntry> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|co| {
                    let port = &port;
                    let policy = &policy;
                    let global_layer = &global_layer;
                    let command_policy = &command_policy;
                    let ui_state = &ui_state;
                    let origins = &origins;
                    let metas = &metas;
                    let canon_want = &canon_want;
                    s.spawn(move || {
                        let rel = co.relative_path.display().to_string();
                        let tpl_path = gitspace_domain::policy::resolved_template_path_with_global(
                            policy,
                            global_layer.as_ref(),
                            &rel,
                        );
                        let configured_default =
                            gitspace_domain::policy::resolved_default_checkout_with_global(
                                policy,
                                global_layer.as_ref(),
                                &rel,
                            );
                        let primary_root = entry.root.path.join(&co.relative_path);
                        let checkout_options = port
                            .repo_checkout_options_with_template(co, tpl_path.as_deref())
                            .unwrap_or_else(|_| {
                                vec![CheckoutOption {
                                    label: rel.clone(),
                                    path: primary_root.clone(),
                                    branch: "当前".into(),
                                    is_primary: true,
                                    is_template: false,
                                }]
                            });
                        let checkouts: Vec<(String, PathBuf)> = checkout_options
                            .iter()
                            .map(|o| (o.label.clone(), o.path.clone()))
                            .collect();
                        let root = checkout_options
                            .first()
                            .map(|o| o.path.clone())
                            .unwrap_or(primary_root);
                        let active_co = preferred_checkout
                            .and_then(|want| {
                                checkouts.iter().position(|(_, p)| {
                                    p == want
                                        || canon_want.is_some()
                                            && p.canonicalize().ok() == *canon_want
                                })
                            })
                            .unwrap_or_else(|| {
                                crate::history::pick_default_checkout(
                                    &root,
                                    Some(&entry.root.path),
                                    &checkout_options,
                                    configured_default.as_deref(),
                                )
                            });
                        let (mut commands, detected) =
                            assemble_repo_commands(&root, &rel, command_policy);
                        apply_command_origins(&mut commands, &rel, origins);
                        crate::repo_ops::apply_command_metas(&mut commands, &rel, metas);
                        if let Some(order) = ui_state.repo_command_order.get(&rel) {
                            apply_repo_command_order(&mut commands, order);
                        }
                        RepoOpsSnapshotEntry {
                            rel,
                            checkout: co.clone(),
                            checkouts,
                            checkout_options,
                            active_co,
                            configured_default_checkout: configured_default,
                            commands,
                            detected,
                        }
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        repos.extend(chunk_results);
    }
    let active_repo = preferred_rel
        .and_then(|want| repos.iter().position(|r| r.rel == want))
        .unwrap_or(0);
    Ok((repos, active_repo))
}

/// 一次性读取检出位置的操作记录与工作区级代码行批注，避免视图层拼装多次查询。
pub fn load_checkout_records_and_annotations(
    db: &LocalRegistry,
    reader: &LocalWorkspace,
    checkout: &CheckoutIdentity,
    ws_key: Option<WorkspaceKey>,
) -> io::Result<(Vec<ActionRecord>, Vec<GitLineAnnotation>)> {
    let records = reader.action_records(checkout)?;
    let annotations = ws_key
        .and_then(|k| db.load_git_annotations(k).ok())
        .unwrap_or_default();
    Ok((records, annotations))
}

/// 单个仓库在 CI/CD 视图中可选的检出目录与全部本地分支快照。
#[derive(Clone, Debug, Default)]
pub struct CicdRepoChoices {
    /// 仓库根目录绝对路径。
    pub repo_root: PathBuf,
    /// 可切换的检出目录（主检出与有效工作树）。
    pub checkouts: Vec<CheckoutOption>,
    /// 全部本地分支名列表。
    pub branches: Vec<String>,
    /// 该仓库在当前策略下生效的默认检出索引（`checkout.default` 解析结果）。
    pub default_checkout_idx: usize,
    /// 该仓库在当前策略下生效的构建生成文件规则（`git.generated_files`）。
    pub generated_files: Vec<String>,
}

/// 工作区 CI/CD 初始化与刷新所需的复合只读快照。
#[derive(Clone, Debug)]
pub struct CicdWorkspaceSnapshot {
    /// 已与仓库清单对齐的 CI/CD 工作区配置（兼容 v1 投影）。
    pub config: CicdWorkspaceConfig,
    /// 已与仓库清单对齐的 CI/CD v2 声明式 DAG 配置。
    pub config_v2: gitspace_domain::cicd::CicdWorkspaceConfigV2,
    /// 各仓库对应的检出与分支选择集合（键：`repo_rel`）。
    pub choices: BTreeMap<String, CicdRepoChoices>,
    /// 已持久化的最近运行历史记录（兼容 v1）。
    pub runs: Vec<CicdRunRecord>,
    /// 已持久化的最近 v2 DAG 运行记录（含历史 v1 自动投影）。
    pub runs_v2: Vec<gitspace_domain::cicd::RunRecordV2>,
    /// 静态发现的外部独立 Bash 部署脚本。
    pub bash_scripts: Vec<ParsedBashScript>,
}

/// 统一执行「读取 CI/CD 配置与策略 → 扫描仓库检出与分支 → 对齐构建目标 → 发现部署脚本」复合流程。
pub fn scan_cicd_workspace(
    db: &LocalRegistry,
    catalog: &Catalog,
    key: WorkspaceKey,
) -> io::Result<CicdWorkspaceSnapshot> {
    let entry = catalog.find(key)?;
    let profile = db.read(entry)?;
    let policy = Some(db.load_active_policy_checked(key)?);
    let global_layer = db.load_global_policy_layer().ok();
    let port = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut repo_pairs = Vec::with_capacity(profile.repositories.len());
    let mut choices = BTreeMap::new();
    for chunk in profile.repositories.chunks(3) {
        let chunk_results: Vec<((String, PathBuf), CicdRepoChoices)> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|co| {
                    let port = &port;
                    let policy = &policy;
                    let global_layer = &global_layer;
                    s.spawn(move || {
                        let rel = co.relative_path.display().to_string();
                        let display = if rel.is_empty() || rel == "." {
                            entry
                                .root
                                .path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| entry.root.path.display().to_string())
                        } else {
                            rel.clone()
                        };
                        let root = entry.root.path.join(&co.relative_path);
                        let tpl_path = policy.as_ref().and_then(|p| {
                            gitspace_domain::policy::resolved_template_path_with_global(
                                p,
                                global_layer.as_ref(),
                                &rel,
                            )
                        });
                        let configured_default = policy.as_ref().and_then(|p| {
                            gitspace_domain::policy::resolved_default_checkout_with_global(
                                p,
                                global_layer.as_ref(),
                                &rel,
                            )
                        });
                        let generated_files = policy
                            .as_ref()
                            .map(|p| {
                                gitspace_domain::policy::resolved_generated_files_with_global(
                                    p,
                                    global_layer.as_ref(),
                                    &rel,
                                )
                            })
                            .unwrap_or_default();
                        let checkouts = port
                            .repo_checkout_options_with_template(co, tpl_path.as_deref())
                            .unwrap_or_else(|_| {
                                vec![CheckoutOption {
                                    label: format!("主检出 · {display}"),
                                    path: root.clone(),
                                    branch: "当前".into(),
                                    is_primary: true,
                                    is_template: false,
                                }]
                            });
                        let default_checkout_idx = crate::history::pick_default_checkout(
                            &root,
                            Some(&entry.root.path),
                            &checkouts,
                            configured_default.as_deref(),
                        );
                        let branches = port.repo_local_branches(co).unwrap_or_default();
                        (
                            (rel, root.clone()),
                            CicdRepoChoices {
                                repo_root: root,
                                checkouts,
                                branches,
                                default_checkout_idx,
                                generated_files,
                            },
                        )
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for (pair, choice) in chunk_results {
            choices.insert(pair.0.clone(), choice);
            repo_pairs.push(pair);
        }
    }
    let raw_v2 = db.load_cicd_config_v2(key)?;
    let config_v2 = if raw_v2.revision.is_none() {
        crate::cicd::v2::seed_v2_config(&entry.root.path, &repo_pairs, policy.as_ref())
    } else {
        raw_v2
    };
    let config = crate::cicd::v2::project_v2_to_v1(&config_v2);
    let (runs, runs_v2) = db.load_cicd_runs_both(key)?;
    let bash_scripts =
        discover_bash_deploy_scripts(&entry.root.path, &config_v2.external_bash_scripts);
    Ok(CicdWorkspaceSnapshot {
        config,
        config_v2,
        choices,
        runs,
        runs_v2,
        bash_scripts,
    })
}

/// 运维首屏单次复合只读扫描结果（复用同一批检出选项，避免重复执行 `git worktree list`）。
#[derive(Clone, Debug)]
pub struct OpsWorkspaceFastSnapshot {
    /// 已装配命令的仓库快照列表。
    pub repos: Vec<RepoOpsSnapshotEntry>,
    /// 当前命中的仓库索引。
    pub active_repo: usize,
    /// 同轮采集的 CI/CD 工作区快照（当 `include_cicd_extras=false` 时分支与脚本留空待后台补齐）。
    pub cicd: CicdWorkspaceSnapshot,
}

/// 单仓快速复合扫描返回元组。
type FastRepoScanItem = (RepoOpsSnapshotEntry, (String, PathBuf), CicdRepoChoices);

/// CI/CD 二阶段后台补齐返回值：`(仓库相对路径 -> 本地分支列表, 发现的外部 Bash 脚本)`。
pub type CicdExtrasScan = (BTreeMap<String, Vec<String>>, Vec<ParsedBashScript>);

/// 单次扫描同时装配仓库运维命令与 CI/CD 检出/配置快照，全链路透传协作取消令牌。
#[allow(clippy::too_many_arguments)]
pub fn scan_ops_workspace_fast(
    db: &LocalRegistry,
    catalog: &Catalog,
    key: WorkspaceKey,
    preferred_rel: Option<&str>,
    preferred_checkout: Option<&Path>,
    include_cicd_extras: bool,
    cancel: &CancelToken,
) -> io::Result<OpsWorkspaceFastSnapshot> {
    cancel.check()?;
    let entry = catalog.find(key)?;
    let profile = db.read(entry)?;
    let command_policy = crate::repo_ops::read_ops_policy(db, key)?;
    let policy = db.load_active_policy_checked(key)?;
    let global_layer = db.load_global_policy_layer().ok();
    let ui_state = db.load_ui_state(key).unwrap_or_default();
    let origins = db.load_command_origins(key)?;
    let metas = db.load_command_metas(key)?;
    let port = LocalWorkspace::with_cancel(db.clone(), catalog.clone(), cancel.clone());
    let canon_want = preferred_checkout.and_then(|p| p.canonicalize().ok());

    let mut repos = Vec::with_capacity(profile.repositories.len());
    let mut repo_pairs = Vec::with_capacity(profile.repositories.len());
    let mut choices = BTreeMap::new();
    for chunk in profile.repositories.chunks(3) {
        cancel.check()?;
        let chunk_results: Vec<io::Result<FastRepoScanItem>> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|co| {
                    let port = &port;
                    let policy = &policy;
                    let global_layer = &global_layer;
                    let command_policy = &command_policy;
                    let ui_state = &ui_state;
                    let origins = &origins;
                    let metas = &metas;
                    let canon_want = &canon_want;
                    s.spawn(move || -> io::Result<_> {
                        cancel.check()?;
                        let rel = co.relative_path.display().to_string();
                        let display = if rel.is_empty() || rel == "." {
                            entry
                                .root
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| entry.root.path.display().to_string())
                        } else {
                            rel.clone()
                        };
                        let tpl_path = gitspace_domain::policy::resolved_template_path_with_global(
                            policy,
                            global_layer.as_ref(),
                            &rel,
                        );
                        let configured_default =
                            gitspace_domain::policy::resolved_default_checkout_with_global(
                                policy,
                                global_layer.as_ref(),
                                &rel,
                            );
                        let generated_files =
                            gitspace_domain::policy::resolved_generated_files_with_global(
                                policy,
                                global_layer.as_ref(),
                                &rel,
                            );
                        let primary_root = entry.root.path.join(&co.relative_path);
                        let (checkout_options, cicd_checkouts) = match port
                            .repo_checkout_options_with_template(co, tpl_path.as_deref())
                        {
                            Ok(opts) => {
                                let cloned = opts.clone();
                                (opts, cloned)
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                            Err(_) => (
                                vec![CheckoutOption {
                                    label: rel.clone(),
                                    path: primary_root.clone(),
                                    branch: "当前".into(),
                                    is_primary: true,
                                    is_template: false,
                                }],
                                vec![CheckoutOption {
                                    label: format!("主检出 · {display}"),
                                    path: primary_root.clone(),
                                    branch: "当前".into(),
                                    is_primary: true,
                                    is_template: false,
                                }],
                            ),
                        };
                        let checkouts: Vec<(String, PathBuf)> = checkout_options
                            .iter()
                            .map(|o| (o.label.clone(), o.path.clone()))
                            .collect();
                        let root = checkout_options
                            .first()
                            .map(|o| o.path.clone())
                            .unwrap_or(primary_root);
                        let default_checkout_idx = crate::history::pick_default_checkout(
                            &root,
                            Some(&entry.root.path),
                            &checkout_options,
                            configured_default.as_deref(),
                        );
                        let active_co = preferred_checkout
                            .and_then(|want| {
                                checkouts.iter().position(|(_, p)| {
                                    p == want
                                        || canon_want.is_some()
                                            && p.canonicalize().ok() == *canon_want
                                })
                            })
                            .unwrap_or(default_checkout_idx);
                        let (mut commands, detected) =
                            assemble_repo_commands(&root, &rel, command_policy);
                        apply_command_origins(&mut commands, &rel, origins);
                        crate::repo_ops::apply_command_metas(&mut commands, &rel, metas);
                        if let Some(order) = ui_state.repo_command_order.get(&rel) {
                            apply_repo_command_order(&mut commands, order);
                        }
                        let branches = if include_cicd_extras {
                            match port.repo_local_branches(co) {
                                Ok(b) => b,
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                                    return Err(e);
                                }
                                Err(_) => Vec::new(),
                            }
                        } else {
                            Vec::new()
                        };
                        let repo_entry = RepoOpsSnapshotEntry {
                            rel: rel.clone(),
                            checkout: co.clone(),
                            checkouts,
                            checkout_options,
                            active_co,
                            configured_default_checkout: configured_default,
                            commands,
                            detected,
                        };
                        let pair = (rel, root.clone());
                        let choice = CicdRepoChoices {
                            repo_root: root,
                            checkouts: cicd_checkouts,
                            branches,
                            default_checkout_idx,
                            generated_files,
                        };
                        Ok((repo_entry, pair, choice))
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for item in chunk_results {
            let (repo_entry, pair, choice) = item?;
            repos.push(repo_entry);
            choices.insert(pair.0.clone(), choice);
            repo_pairs.push(pair);
        }
    }
    cancel.check()?;
    let active_repo = preferred_rel
        .and_then(|want| repos.iter().position(|r| r.rel == want))
        .unwrap_or(0);
    let raw_v2 = db.load_cicd_config_v2(key)?;
    let config_v2 = if raw_v2.revision.is_none() {
        crate::cicd::v2::seed_v2_config(&entry.root.path, &repo_pairs, Some(&policy))
    } else {
        raw_v2
    };
    let config = crate::cicd::v2::project_v2_to_v1(&config_v2);
    let (runs, runs_v2) = db.load_cicd_runs_both(key)?;
    cancel.check()?;
    let bash_scripts = if include_cicd_extras {
        discover_bash_deploy_scripts(&entry.root.path, &config_v2.external_bash_scripts)
    } else {
        Vec::new()
    };
    Ok(OpsWorkspaceFastSnapshot {
        repos,
        active_repo,
        cicd: CicdWorkspaceSnapshot {
            config,
            config_v2,
            choices,
            runs,
            runs_v2,
            bash_scripts,
        },
    })
}

/// 运维二阶段后台补齐：并行读取各仓本地分支清单并发现外部 Bash 部署脚本，支持协作取消。
pub fn scan_cicd_branches_and_scripts(
    db: &LocalRegistry,
    catalog: &Catalog,
    key: WorkspaceKey,
    extra_bash_scripts: &[String],
    cancel: &CancelToken,
) -> io::Result<CicdExtrasScan> {
    cancel.check()?;
    let entry = catalog.find(key)?;
    let profile = db.read(entry)?;
    let port = LocalWorkspace::with_cancel(db.clone(), catalog.clone(), cancel.clone());
    let mut branches_map = BTreeMap::new();
    for chunk in profile.repositories.chunks(3) {
        cancel.check()?;
        let chunk_results: Vec<io::Result<(String, Vec<String>)>> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|co| {
                    let port = &port;
                    s.spawn(move || -> io::Result<_> {
                        cancel.check()?;
                        let rel = co.relative_path.display().to_string();
                        let branches = match port.repo_local_branches(co) {
                            Ok(b) => b,
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                            Err(_) => Vec::new(),
                        };
                        Ok((rel, branches))
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for item in chunk_results {
            let (rel, branches) = item?;
            branches_map.insert(rel, branches);
        }
    }
    cancel.check()?;
    let bash_scripts = discover_bash_deploy_scripts(&entry.root.path, extra_bash_scripts);
    Ok((branches_map, bash_scripts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity;
    use gitspace_application::{Registration, WorkspaceRef};
    use tempfile::tempdir;
    use uuid::Uuid;

    #[test]
    fn facade_returns_clear_error_when_workspace_or_agent_missing() -> io::Result<()> {
        let dir = tempdir()?;
        let db = LocalRegistry::at(dir.path().to_path_buf());
        let empty_catalog = Catalog {
            active: None,
            workspaces: Vec::new(),
        };
        let missing_key = WorkspaceKey::fresh();
        assert!(scan_repo_ops_workspace(&db, &empty_catalog, missing_key, None, None).is_err());
        assert!(scan_cicd_workspace(&db, &empty_catalog, missing_key).is_err());
        assert!(generate_ai_commit_message(&db, dir.path(), "main").is_err());
        Ok(())
    }

    #[test]
    fn scan_cicd_workspace_loads_minimal_registered_repo() -> io::Result<()> {
        let dir = tempdir()?;
        let ws_root = dir.path().join("demo-ws");
        std::fs::create_dir_all(&ws_root)?;
        let ws_canon = ws_root.canonicalize()?;
        let status = std::process::Command::new("git")
            .current_dir(&ws_canon)
            .args(["init", "-b", "main"])
            .status()?;
        assert!(status.success());
        let db = LocalRegistry::at(dir.path().join("registry"));
        let key = WorkspaceKey::fresh();
        let common = identity(&ws_canon.join(".git"))?;
        let co = CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: key,
                common,
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(key);
        next.workspaces.push(entry);
        db.publish(&before, &next, Some(&profile))?;
        let snap = scan_cicd_workspace(&db, &next, key)?;
        assert_eq!(snap.choices.len(), 1);
        assert!(snap.choices.contains_key("."));
        assert!(snap.runs.is_empty());
        assert!(snap.bash_scripts.is_empty());
        Ok(())
    }

    #[test]
    fn scan_ops_workspace_fast_matches_full_scans_and_honors_cancel() -> io::Result<()> {
        let dir = tempdir()?;
        let ws_root = dir.path().join("ops-fast-ws");
        std::fs::create_dir_all(&ws_root)?;
        let ws_canon = ws_root.canonicalize()?;
        let git = |args: &[&str]| -> io::Result<()> {
            let ok = std::process::Command::new("git")
                .current_dir(&ws_canon)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .status()?
                .success();
            if !ok {
                return Err(io::Error::other(format!("git {args:?} failed")));
            }
            Ok(())
        };
        git(&["init", "-b", "main"])?;
        std::fs::write(ws_canon.join("README.md"), "demo\n")?;
        git(&["add", "README.md"])?;
        git(&["commit", "-m", "init"])?;
        git(&["branch", "feat/demo"])?;

        let db = LocalRegistry::at(dir.path().join("registry"));
        let key = WorkspaceKey::fresh();
        let common = identity(&ws_canon.join(".git"))?;
        let co = CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: key,
                common,
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(key);
        next.workspaces.push(entry);
        db.publish(&before, &next, Some(&profile))?;

        let (ops_ref, active_ref) = scan_repo_ops_workspace(&db, &next, key, None, None)?;
        let cicd_ref = scan_cicd_workspace(&db, &next, key)?;
        let live = CancelToken::new();

        let full_fast = scan_ops_workspace_fast(&db, &next, key, None, None, true, &live)?;
        assert_eq!(full_fast.active_repo, active_ref);
        assert_eq!(full_fast.repos.len(), ops_ref.len());
        assert_eq!(full_fast.repos[0].rel, ops_ref[0].rel);
        assert_eq!(full_fast.repos[0].checkouts, ops_ref[0].checkouts);
        assert_eq!(full_fast.repos[0].commands, ops_ref[0].commands);
        assert_eq!(
            full_fast.cicd.choices["."].branches,
            cicd_ref.choices["."].branches
        );
        assert_eq!(
            full_fast.cicd.choices["."].checkouts,
            cicd_ref.choices["."].checkouts
        );
        assert_eq!(full_fast.cicd.bash_scripts, cicd_ref.bash_scripts);

        let stage1 = scan_ops_workspace_fast(&db, &next, key, None, None, false, &live)?;
        assert!(stage1.cicd.choices["."].branches.is_empty());
        assert!(stage1.cicd.bash_scripts.is_empty());
        let (branches, scripts) = scan_cicd_branches_and_scripts(
            &db,
            &next,
            key,
            &stage1.cicd.config_v2.external_bash_scripts,
            &live,
        )?;
        assert_eq!(branches["."], cicd_ref.choices["."].branches);
        assert_eq!(scripts, cicd_ref.bash_scripts);

        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            scan_ops_workspace_fast(&db, &next, key, None, None, true, &cancelled)
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::Interrupted)
        );
        assert_eq!(
            scan_cicd_branches_and_scripts(&db, &next, key, &[], &cancelled)
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::Interrupted)
        );
        Ok(())
    }
}
