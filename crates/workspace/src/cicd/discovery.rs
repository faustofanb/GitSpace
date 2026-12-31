//! 根据工作区仓库清单与策略配置自动初始化/对账 CI/CD 构建目标。

use super::{
    DeployStage, bash_parser,
    config::{
        CicdResources, CicdTargetConfig, CicdWorkspaceConfig, default_environments, default_origin,
    },
};
use gitspace_domain::{
    discovery::{Layer, Override},
    policy::Policy,
};
use std::path::{Path, PathBuf};

/// 从策略读取某字段的覆写字符串列表（单仓 > 工作区 > 预设 > 全局）。
fn policy_list(
    global: Option<&Layer>,
    policy: Option<&Policy>,
    repo_rel: &str,
    field: &str,
) -> Option<Vec<String>> {
    if let Some(p) = policy {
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
    }
    if let Some(ov) = global.and_then(|l| l.get(field)) {
        match ov {
            Override::Set(v) => return Some(v.clone()),
            Override::Clear | Override::Disable => return Some(Vec::new()),
            Override::Inherit | Override::Use(_) => {}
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
    seed_cicd_targets_with_global(workspace_root, repos, None, policy)
}

/// 只读探测仓库清单并叠加全局策略层生成默认 CI/CD 目标配置。
pub fn seed_cicd_targets_with_global(
    workspace_root: &Path,
    repos: &[(String, PathBuf)],
    global: Option<&Layer>,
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
        if let Some(cmd) = policy_list(global, policy, rel, "cicd.build")
            && !cmd.is_empty()
        {
            target.build_cmd = cmd;
        }
        if let Some(art) = policy_list(global, policy, rel, "cicd.artifact")
            && let Some(first) = art.first()
        {
            target.artifact_path = first.clone();
        }
        if let Some(ecmd) = policy_list(global, policy, rel, "cicd.extra_build")
            && !ecmd.is_empty()
        {
            target.extra_build_cmd = ecmd;
        }
        if let Some(eart) = policy_list(global, policy, rel, "cicd.extra_artifact")
            && let Some(first) = eart.first()
        {
            target.extra_artifact_path = first.clone();
            if target.extra_label.is_none() && !first.is_empty() {
                target.extra_label = Some("附属产物".into());
            }
        }
        if let Some(req) = policy_list(global, policy, rel, "cicd.extra_requires_primary")
            && let Some(v) = req.first()
        {
            target.extra_requires_primary = v != "false" && v != "0";
        }
        if let Some(dep) = policy_list(global, policy, rel, "cicd.deploy")
            && !dep.is_empty()
        {
            target.deploy_cmd_override = dep;
        }
        if let Some(key) = policy_list(global, policy, rel, "cicd.target")
            && let Some(first) = key.first()
        {
            target.deploy_target_key = first.clone();
        }
        targets.push(target);
    }
    let mut resources = CicdResources::default();
    if let Some(w) = policy_list(global, policy, "", "cicd.workers")
        .and_then(|v| v.first().and_then(|s| s.parse::<usize>().ok()))
    {
        resources.build_workers = w.clamp(1, 8);
    }
    if let Some(h) = policy_list(global, policy, "", "cicd.node_heap_mb")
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
pub(super) fn base_target_config(rel: &str, key: String) -> CicdTargetConfig {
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
