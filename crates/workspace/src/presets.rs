//! 开箱即用的工作区自动配置与发现预设。
//! 仅根据真实磁盘清单与本地 Git 分支事实自动装配规则，不硬编码任何客户名、内网地址或私有分支。

use crate::cicd::{CicdWorkspaceConfig, seed_cicd_targets};
use gitspace_domain::{
    discovery::{DiscoveryConfig, Layer, Override, Provider},
    policy::{Pack, Policy},
};
use std::path::{Path, PathBuf};

/// 内置场景预设类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetProfile {
    /// 全栈多仓 · 固定模板（推荐：JVM + pnpm Web + UniApp/Pad/PDA 固定模板树 + 离线依赖安装 + 本地 CI/CD）。
    FullstackFixedTemplate,
    /// 全栈多仓 · 多发布线交付（在固定模板基础上自动识别 release/prod 候选发布线）。
    MultiLineDelivery,
    /// 通用单/多仓 · 直取开发线（无固定模板树，直接从当前开发分支派生任务树）。
    LightweightDirect,
    /// 主干开发 · 仅快进（适合小团队高频迭代，默认主干仅快进同步）。
    TrunkFastForward,
}

impl PresetProfile {
    /// 全部内置场景预设（按推荐顺序）。
    pub const ALL: &'static [Self] = &[
        Self::FullstackFixedTemplate,
        Self::MultiLineDelivery,
        Self::LightweightDirect,
        Self::TrunkFastForward,
    ];

    /// 简短中文标题。
    pub fn title(self) -> &'static str {
        match self {
            Self::FullstackFixedTemplate => "全栈多仓 · 固定模板",
            Self::MultiLineDelivery => "全栈多仓 · 多发布线",
            Self::LightweightDirect => "通用 · 直取开发线",
            Self::TrunkFastForward => "主干开发 · 仅快进",
        }
    }

    /// 推荐徽章。
    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::FullstackFixedTemplate => Some("推荐"),
            Self::MultiLineDelivery => Some("多线交付"),
            _ => None,
        }
    }

    /// 一句话场景说明。
    pub fn desc(self) -> &'static str {
        match self {
            Self::FullstackFixedTemplate => {
                "自动识别 Maven/pnpm/UniApp/Rust/Go 仓库，装配固定模板树、离线安装、最小编译与构建打包。"
            }
            Self::MultiLineDelivery => {
                "继承固定模板全套规则，并自动从各仓本地分支中提取 release/prod 候选发布目标线。"
            }
            Self::LightweightDirect => {
                "免建固定模板树，直接基于各仓上游开发分支派生任务树并装配工具链与构建任务。"
            }
            Self::TrunkFastForward => {
                "采用主干开发策略，同步方式限定仅快进，适合高频小步提交的仓库。"
            }
        }
    }
}

/// 一键套用预设后生成的完整三件套配置。
#[derive(Clone, Debug)]
pub struct GeneratedPreset {
    /// 发现配置（`discovery.json`）。
    pub discovery: DiscoveryConfig,
    /// 策略草稿（`policy.json`）。
    pub policy: Policy,
    /// 本地 CI/CD 配置（`cicd-config.json`）。
    pub cicd: CicdWorkspaceConfig,
    /// 给用户展示的中文装配摘要。
    pub summary: String,
}

/// 只读检测单仓 `package.json` 的 `scripts` 对象是否包含指定键（拒绝软链且限幅 512 KiB，零进程调用）。
fn has_package_script(root: &Path, name: &str) -> bool {
    let Ok(bytes) = crate::registry::read_regular(&root.join("package.json"), 512 * 1024) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    val.get("scripts")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|scripts| scripts.contains_key(name))
}

/// 构造通用的多仓排除目录与工具链自动发现配置。
fn build_discovery() -> DiscoveryConfig {
    let mut cfg = DiscoveryConfig {
        providers: vec![
            Provider {
                id: "auto-maven".into(),
                field: "tool.jvm".into(),
                requires: ["pom.xml".into()].into_iter().collect(),
                priority: 10,
                values: vec!["maven".into()],
            },
            Provider {
                id: "auto-pnpm".into(),
                field: "tool.node".into(),
                requires: ["package.json".into(), "pnpm-lock.yaml".into()]
                    .into_iter()
                    .collect(),
                priority: 10,
                values: vec!["pnpm".into()],
            },
            Provider {
                id: "auto-rust".into(),
                field: "tool.rust".into(),
                requires: ["Cargo.toml".into()].into_iter().collect(),
                priority: 10,
                values: vec!["cargo".into()],
            },
            Provider {
                id: "auto-go".into(),
                field: "tool.go".into(),
                requires: ["go.mod".into()].into_iter().collect(),
                priority: 10,
                values: vec!["go".into()],
            },
        ],
        ..DiscoveryConfig::default()
    };
    cfg.workspace.insert(
        "scan.exclude".into(),
        Override::Set(vec![
            "node_modules".into(),
            "target".into(),
            "dist".into(),
            "vendor".into(),
            "build".into(),
            "__pycache__".into(),
            ".worktree".into(),
            ".worktrees".into(),
            "deploy".into(),
            "logs".into(),
            "outputs".into(),
            "artifacts".into(),
            "db-backups".into(),
        ]),
    );
    cfg
}

/// 根据选定预设与已登记仓库的真实特征/本地分支，生成开箱即用的发现、策略与本地 CI/CD 配置。
///
/// `repos` 元素为 `(相对路径, 绝对路径, 当前主检出分支名, 本地分支清单)`。
pub fn generate_workspace_preset(
    kind: PresetProfile,
    workspace_root: &Path,
    repos: &[(String, PathBuf, Option<String>, Vec<String>)],
) -> GeneratedPreset {
    let discovery = build_discovery();
    let mut policy = Policy {
        schema_version: 1,
        pack: match kind {
            PresetProfile::FullstackFixedTemplate | PresetProfile::MultiLineDelivery => Pack::Fixed,
            PresetProfile::LightweightDirect => Pack::General,
            PresetProfile::TrunkFastForward => Pack::TrunkBased,
        },
        providers: vec![Provider {
            id: "offline-pnpm".into(),
            field: "installer".into(),
            requires: ["package.json".into(), "pnpm-lock.yaml".into()]
                .into_iter()
                .collect(),
            priority: 10,
            values: vec![
                "pnpm".into(),
                "install".into(),
                "--offline".into(),
                "--frozen-lockfile".into(),
            ],
        }],
        ..Policy::default()
    };

    // 工作区层通用规则
    match kind {
        PresetProfile::FullstackFixedTemplate | PresetProfile::MultiLineDelivery => {
            policy
                .workspace
                .insert("template.placement".into(), Override::Use("fixed".into()));
            policy.workspace.insert(
                "template.path".into(),
                Override::Set(vec![".worktrees/.templates/{repo}".into()]),
            );
            policy.workspace.insert(
                "task.path".into(),
                Override::Set(vec![".worktrees/{id}__{slug}/{repo}".into()]),
            );
            policy.workspace.insert(
                "task.branch".into(),
                Override::Set(vec!["feature/{id}__{slug}".into()]),
            );
            policy.workspace.insert(
                "sync.when".into(),
                Override::Set(vec!["before_create".into()]),
            );
            policy
                .workspace
                .insert("sync.method".into(), Override::Set(vec!["merge".into()]));
        }
        PresetProfile::LightweightDirect => {
            policy
                .workspace
                .insert("template.placement".into(), Override::Use("direct".into()));
            policy.workspace.insert(
                "task.path".into(),
                Override::Set(vec![".worktrees/{id}__{slug}/{repo}".into()]),
            );
            policy.workspace.insert(
                "task.branch".into(),
                Override::Set(vec!["task/{id}--{round}".into()]),
            );
        }
        PresetProfile::TrunkFastForward => {
            policy
                .workspace
                .insert("template.placement".into(), Override::Use("direct".into()));
            policy
                .workspace
                .insert("sync.method".into(), Override::Set(vec!["ff_only".into()]));
        }
    }
    policy.workspace.insert(
        "delivery.commit".into(),
        Override::Set(vec!["human".into()]),
    );

    let mut matched_repos = 0usize;
    let mut release_lines_total = 0usize;
    let mut env_copies = 0usize;

    for (rel, root, head_branch, branches) in repos {
        let mut layer = Layer::new();
        let has = |name: &str| root.join(name).exists();

        // 避免把明显的临时发布/热修分支盲目固化为 upstream；优先选择开发主线或主检出常规分支。
        let looks_ephemeral_branch = |name: &str| {
            let low = name.to_ascii_lowercase();
            low.contains("release/")
                || low.contains("hotfix/")
                || low.ends_with("/prod")
                || low == "prod"
                || low.contains("/tmp")
        };
        let picked_upstream = head_branch
            .as_deref()
            .filter(|s| !s.is_empty() && !looks_ephemeral_branch(s))
            .map(str::to_owned)
            .or_else(|| {
                ["develop", "dev", "main", "master"]
                    .into_iter()
                    .find(|cand| branches.iter().any(|b| b == cand))
                    .map(str::to_owned)
            })
            .or_else(|| {
                head_branch
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        if let Some(br) = picked_upstream {
            layer.insert("role.upstream".into(), Override::Set(vec![br]));
        }
        if matches!(
            kind,
            PresetProfile::FullstackFixedTemplate | PresetProfile::MultiLineDelivery
        ) {
            // 优先从 Git 真实工作树中探测位于 `.templates/` 下的模板分支与自定义路径（不局限于 `local` 分支名）。
            let detected_tpl = gitspace_git::inspect(root).ok().and_then(|snap| {
                snap.occupied.into_iter().find_map(|wt| {
                    if wt.prunable {
                        return None;
                    }
                    let rel_wt = wt.path.strip_prefix(workspace_root).ok()?;
                    if !rel_wt.components().any(|c| c.as_os_str() == ".templates") {
                        return None;
                    }
                    let rel_str = rel_wt.display().to_string().replace('\\', "/");
                    let br = match wt.head {
                        Some(gitspace_domain::Head::Branch(name)) => Some(name),
                        _ => None,
                    };
                    Some((rel_str, br))
                })
            });
            if let Some((tpl_rel, tpl_br)) = detected_tpl {
                layer.insert("template.path".into(), Override::Set(vec![tpl_rel]));
                if let Some(br) = tpl_br {
                    layer.insert("role.template".into(), Override::Set(vec![br]));
                }
            } else if branches.iter().any(|b| b == "local") {
                layer.insert("role.template".into(), Override::Set(vec!["local".into()]));
            }
        }

        // 根据技术栈清单自动装配最小编译与构建命令
        if has("pom.xml") {
            layer.insert(
                "job.compile".into(),
                Override::Set(vec![
                    "compile".into(),
                    "mvn".into(),
                    "-q".into(),
                    "-DskipTests".into(),
                    "compile".into(),
                ]),
            );
            layer.insert(
                "cicd.build".into(),
                Override::Set(vec![
                    "mvn".into(),
                    "-B".into(),
                    "clean".into(),
                    "package".into(),
                    "-Dmaven.compile.fork=true".into(),
                    "-Dmaven.test.skip=true".into(),
                ]),
            );
            matched_repos += 1;
        } else if has("package.json") {
            let is_uniapp = has("pages.config.ts")
                || has("manifest.config.ts")
                || root.join("src/manifest.json").exists();
            let is_pnpm = has("pnpm-lock.yaml");
            if is_uniapp {
                let gen_files: Vec<String> = [
                    "src/auto-imports.d.ts",
                    "src/components.d.ts",
                    "src/manifest.json",
                ]
                .into_iter()
                .filter(|rel_f| root.join(rel_f).exists())
                .map(str::to_owned)
                .collect();
                if !gen_files.is_empty() {
                    layer.insert("git.generated_files".into(), Override::Set(gen_files));
                }
                if has_package_script(root, "type-check") {
                    layer.insert(
                        "job.compile".into(),
                        Override::Set(vec![
                            "compile".into(),
                            if is_pnpm { "pnpm" } else { "npm" }.into(),
                            "run".into(),
                            "type-check".into(),
                        ]),
                    );
                }
                layer.insert(
                    "cicd.build".into(),
                    Override::Set(vec![
                        if is_pnpm { "pnpm" } else { "npm" }.into(),
                        "run".into(),
                        "build".into(),
                    ]),
                );
                layer.insert(
                    "cicd.artifact".into(),
                    Override::Set(vec!["dist/build/dist.zip".into()]),
                );
                if has_package_script(root, "build:app-android") {
                    layer.insert(
                        "cicd.extra_build".into(),
                        Override::Set(vec![
                            if is_pnpm { "pnpm" } else { "npm" }.into(),
                            "run".into(),
                            "build:app-android".into(),
                        ]),
                    );
                    layer.insert(
                        "cicd.extra_artifact".into(),
                        Override::Set(vec!["dist/build/app".into()]),
                    );
                }
            } else {
                // Web 工程：通用浅层探测根目录及一级 `apps/*/`、`packages/*/` 下被 Git 忽略的 `.env.development*` / `.env.local`。
                let mut copies = discover_ignored_env_files(root);
                copies.sort();
                copies.dedup();
                if !copies.is_empty() {
                    env_copies += copies.len();
                    layer.insert("init.copy".into(), Override::Set(copies));
                }
                if has_package_script(root, "check:type") {
                    layer.insert(
                        "job.compile".into(),
                        Override::Set(vec![
                            "compile".into(),
                            if is_pnpm { "pnpm" } else { "npm" }.into(),
                            "run".into(),
                            "check:type".into(),
                        ]),
                    );
                } else if has_package_script(root, "typecheck") {
                    layer.insert(
                        "job.compile".into(),
                        Override::Set(vec![
                            "compile".into(),
                            if is_pnpm { "pnpm" } else { "npm" }.into(),
                            "run".into(),
                            "typecheck".into(),
                        ]),
                    );
                }
                layer.insert(
                    "cicd.build".into(),
                    Override::Set(vec![
                        if is_pnpm { "pnpm" } else { "npm" }.into(),
                        "run".into(),
                        "build".into(),
                    ]),
                );
                layer.insert("cicd.artifact".into(), Override::Set(vec!["dist".into()]));
            }
            matched_repos += 1;
        } else if has("Cargo.toml") {
            layer.insert(
                "job.compile".into(),
                Override::Set(vec!["compile".into(), "cargo".into(), "check".into()]),
            );
            layer.insert(
                "cicd.build".into(),
                Override::Set(vec!["cargo".into(), "build".into(), "--release".into()]),
            );
            matched_repos += 1;
        } else if has("go.mod") {
            layer.insert(
                "job.compile".into(),
                Override::Set(vec![
                    "compile".into(),
                    "go".into(),
                    "build".into(),
                    "./...".into(),
                ]),
            );
            matched_repos += 1;
        }

        // 多发布线预设：只读提取名称包含 release/ 或 prod 的本地分支作为候选目标线
        if kind == PresetProfile::MultiLineDelivery {
            let targets: Vec<String> = branches
                .iter()
                .filter(|b| {
                    let low = b.to_ascii_lowercase();
                    low.contains("release/") || low.ends_with("/prod") || low == "prod"
                })
                .take(8)
                .cloned()
                .collect();
            if !targets.is_empty() {
                release_lines_total += targets.len();
                layer.insert("delivery.targets".into(), Override::Set(targets));
            }
        }

        if !layer.is_empty() {
            policy.repositories.insert(rel.clone(), layer);
        }
    }

    let repo_pairs: Vec<(String, PathBuf)> = repos
        .iter()
        .map(|(rel, path, _, _)| (rel.clone(), path.clone()))
        .collect();
    let cicd = seed_cicd_targets(workspace_root, &repo_pairs, Some(&policy));

    let mut summary = format!(
        "已套用「{}」：自动识别并配置 {matched_repos}/{} 个仓库",
        kind.title(),
        repos.len()
    );
    if env_copies > 0 {
        summary.push_str(&format!("，含 {env_copies} 处环境文件复制建议"));
    }
    if release_lines_total > 0 {
        summary.push_str(&format!("，识别 {release_lines_total} 条候选发布线"));
    }

    GeneratedPreset {
        discovery,
        policy,
        cicd,
        summary,
    }
}

/// 通用浅层探测根目录及一级 `apps/*/`、`packages/*/` 下被 Git 忽略的 `.env.development*` 与 `.env.local` 文件。
fn discover_ignored_env_files(root: &Path) -> Vec<String> {
    let mut scan_dirs: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    for group in ["apps", "packages"] {
        let group_dir = root.join(group);
        let Ok(meta) = std::fs::symlink_metadata(&group_dir) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&group_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with('.') {
                continue;
            }
            scan_dirs.push((entry.path(), format!("{group}/{name_str}/")));
        }
    }
    let mut out = Vec::new();
    for (dir, prefix) in scan_dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !(name_str == ".env.local" || name_str.starts_with(".env.development")) {
                continue;
            }
            let rel = format!("{prefix}{name_str}");
            if gitspace_git::trees::ignored(root, Path::new(&rel)).is_ok() {
                out.push(rel);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn has_package_script_matches_exact_key_and_rejects_symlink() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::write(
            root.join("package.json"),
            r#"{"name":"demo","description":"has build:h5 in text","scripts":{"dev":"vite","build":"vite build"}}"#,
        )?;
        assert!(has_package_script(root, "build"));
        assert!(!has_package_script(root, "build:h5"));

        #[cfg(unix)]
        {
            let link_root = tmp.path().join("linked");
            fs::create_dir_all(&link_root)?;
            std::os::unix::fs::symlink(root.join("package.json"), link_root.join("package.json"))?;
            assert!(!has_package_script(&link_root, "build"));
        }
        Ok(())
    }

    #[test]
    fn generate_workspace_preset_detects_rust_and_multi_line_targets() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("api");
        fs::create_dir_all(&repo)?;
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"api\"\nversion = \"0.1.0\"\n",
        )?;
        let repos = vec![(
            "api".to_owned(),
            repo,
            Some("main".to_owned()),
            vec![
                "main".to_owned(),
                "release/v1".to_owned(),
                "prod".to_owned(),
            ],
        )];
        let preset =
            generate_workspace_preset(PresetProfile::MultiLineDelivery, tmp.path(), &repos);
        assert_eq!(preset.policy.pack, Pack::Fixed);
        assert!(preset.summary.contains("1/1"));
        assert!(preset.summary.contains("2 条候选发布线"));
        let layer = preset
            .policy
            .repositories
            .get("api")
            .ok_or_else(|| std::io::Error::other("missing api layer"))?;
        assert!(layer.contains_key("job.compile"));
        assert_eq!(
            layer.get("delivery.targets"),
            Some(&Override::Set(vec![
                "release/v1".to_owned(),
                "prod".to_owned()
            ]))
        );
        Ok(())
    }

    #[test]
    fn discover_ignored_env_files_scans_root_apps_and_packages_only() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let status = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(root)
            .status()?;
        assert!(status.success());
        fs::write(root.join(".gitignore"), ".env.local\n.env.development*\n")?;
        fs::write(root.join(".env.local"), "A=1\n")?;
        fs::write(root.join(".env"), "TRACKED=1\n")?;
        fs::create_dir_all(root.join("apps/web-a"))?;
        fs::write(root.join("apps/web-a/.env.development.local"), "B=2\n")?;
        fs::create_dir_all(root.join("packages/ui"))?;
        fs::write(root.join("packages/ui/.env.local"), "C=3\n")?;
        fs::create_dir_all(root.join("apps/.hidden"))?;
        fs::write(root.join("apps/.hidden/.env.local"), "SKIP=1\n")?;
        fs::create_dir_all(root.join("apps/deep/nested"))?;
        fs::write(root.join("apps/deep/nested/.env.local"), "SKIP=2\n")?;

        let mut found = discover_ignored_env_files(root);
        found.sort();
        assert_eq!(
            found,
            vec![
                ".env.local".to_owned(),
                "apps/web-a/.env.development.local".to_owned(),
                "packages/ui/.env.local".to_owned(),
            ]
        );
        Ok(())
    }
}
