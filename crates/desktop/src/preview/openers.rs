//! 统一外部软件与终端打开入口。根据本机探测、用户自定义软件与当前工作区策略
//! 解析每个仓库生效的默认编辑器和默认终端，并通过结构化参数安全启动（无 shell 拼接）。

use super::*;
use gitspace_domain::policy::Policy;
use gitspace_workspace::{
    ExternalApp, ExternalAppKind, ResolvedOpeners, launch_external_app, resolve_repo_openers,
};
use std::path::PathBuf;

impl WorkspacePreview {
    /// 按当前仓库路径与工作区策略解析生效的默认编辑器、默认终端和可用软件清单。
    pub(super) fn resolved_openers_for(&self, repo_rel: &str) -> ResolvedOpeners {
        let cfg = self
            .workspace_db()
            .ok()
            .and_then(|db| db.load_external_apps().ok())
            .unwrap_or_default();
        let policy: Option<Policy> = self
            .session
            .catalog
            .active
            .and_then(|key| {
                self.workspace_db()
                    .ok()
                    .and_then(|db| db.read_policy_draft_text(key).ok())
            })
            .and_then(|raw| LocalRegistry::parse_policy(&raw).ok());
        let features = self.detected_features_for(repo_rel);
        resolve_repo_openers(&cfg, policy.as_ref(), repo_rel, &features)
    }

    /// 按磁盘清单只读收集指定仓库的技术栈特征，用于自动装配默认 IDE。
    pub(super) fn detected_features_for(&self, repo_rel: &str) -> Vec<String> {
        let Some(prof) = &self.session.profile else {
            return Vec::new();
        };
        let dir = prof.workspace.root.path.join(repo_rel);
        let mut features = Vec::new();
        for name in [
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            "package.json",
            "pnpm-lock.yaml",
            "pages.config.ts",
            "manifest.config.ts",
            "Cargo.toml",
            "go.mod",
        ] {
            if dir.join(name).exists() {
                features.push(name.to_owned());
            }
        }
        if dir.join("src/manifest.json").exists() {
            features.push("uniapp".into());
        }
        features
    }

    /// 按仓库相对路径从绝对检出路径推断所属仓库键（回退取末尾目录名）。
    pub(super) fn repo_rel_for_dir(&self, dir: &Path) -> String {
        if let Some(prof) = &self.session.profile {
            if let Ok(rel) = dir.strip_prefix(&prof.workspace.root.path) {
                let s = rel.display().to_string();
                if prof
                    .repositories
                    .iter()
                    .any(|r| r.relative_path.display().to_string() == s)
                {
                    return s;
                }
            }
            if let Some(repo) = prof.repositories.iter().find(|r| {
                let primary = prof.workspace.root.path.join(&r.relative_path);
                dir == primary
            }) {
                return repo.relative_path.display().to_string();
            }
        }
        dir.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(".")
            .to_owned()
    }

    /// 使用默认编辑器、默认终端或指定第三方软件打开给定目录。
    pub(super) fn open_path_in_external(
        &mut self,
        dir: PathBuf,
        repo_rel: &str,
        branch: Option<&str>,
        app_id: Option<&str>,
        prefer_terminal: bool,
        cx: &mut Context<Self>,
    ) {
        let resolved = self.resolved_openers_for(repo_rel);
        let chosen: Option<ExternalApp> = if let Some(id) = app_id {
            resolved.available.into_iter().find(|a| a.id == id)
        } else if prefer_terminal {
            resolved.terminal
        } else {
            resolved.editor
        };
        let Some(app) = chosen else {
            let label = if prefer_terminal {
                "终端"
            } else {
                "编辑器"
            };
            self.error = Some(format!(
                "仓库「{repo_rel}」未配置可用{label}，请前往「设置 → 外部软件与终端」配置。"
            ));
            cx.notify();
            return;
        };
        match launch_external_app(&app, &dir, repo_rel, branch) {
            Ok(()) => {
                self.error = None;
                self.receipt = Some(format!("已用「{}」打开 · {}", app.name, dir.display()));
            }
            Err(e) => {
                self.error = Some(format!("打开失败 · {e}"));
            }
        }
        cx.notify();
    }

    /// 可复用的「打开方式」下拉按钮：顶部直列默认编辑器与默认终端，下接全部可用软件。
    pub(super) fn open_menu_button(
        &self,
        id: impl Into<ElementId>,
        dir: PathBuf,
        repo_rel: String,
        branch: Option<String>,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let resolved = self.resolved_openers_for(&repo_rel);
        let owner = cx.weak_entity();
        let btn = Button::new(id)
            .when(compact, |b| b.xsmall().ghost())
            .when(!compact, |b| b.small().outline())
            .icon(shell::icon("external-link").size(px(13.)))
            .when(!compact, |b| b.label("打开方式"))
            .tooltip("用第三方软件或终端打开此目录");
        btn.dropdown_menu(move |mut menu, _, _| {
            if let Some(ed) = &resolved.editor {
                let (owner, dir, rel, br, aid) = (
                    owner.clone(),
                    dir.clone(),
                    repo_rel.clone(),
                    branch.clone(),
                    ed.id.clone(),
                );
                menu = menu.item(
                    PopupMenuItem::new(format!("默认编辑器 · {}", ed.name))
                        .icon(shell::icon("code"))
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |v, cx| {
                                v.open_path_in_external(
                                    dir.clone(),
                                    &rel,
                                    br.as_deref(),
                                    Some(&aid),
                                    false,
                                    cx,
                                );
                            });
                        }),
                );
            }
            if let Some(tm) = &resolved.terminal {
                let (owner, dir, rel, br, aid) = (
                    owner.clone(),
                    dir.clone(),
                    repo_rel.clone(),
                    branch.clone(),
                    tm.id.clone(),
                );
                menu = menu.item(
                    PopupMenuItem::new(format!("默认终端 · {}", tm.name))
                        .icon(shell::icon("square-terminal"))
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |v, cx| {
                                v.open_path_in_external(
                                    dir.clone(),
                                    &rel,
                                    br.as_deref(),
                                    Some(&aid),
                                    true,
                                    cx,
                                );
                            });
                        }),
                );
            }
            if !resolved.available.is_empty() {
                menu = menu.separator();
                for app in &resolved.available {
                    let glyph = match app.kind {
                        ExternalAppKind::Terminal => "terminal",
                        ExternalAppKind::Editor => "code",
                        ExternalAppKind::Other => "folder-open",
                    };
                    let (owner, dir, rel, br, aid, is_term) = (
                        owner.clone(),
                        dir.clone(),
                        repo_rel.clone(),
                        branch.clone(),
                        app.id.clone(),
                        app.kind == ExternalAppKind::Terminal,
                    );
                    menu = menu.item(
                        PopupMenuItem::new(app.name.clone())
                            .icon(shell::icon(glyph))
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |v, cx| {
                                    v.open_path_in_external(
                                        dir.clone(),
                                        &rel,
                                        br.as_deref(),
                                        Some(&aid),
                                        is_term,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
            }
            let owner_cfg = owner.clone();
            menu.separator().item(
                PopupMenuItem::new("管理外部软件与终端…")
                    .icon(shell::icon("settings"))
                    .on_click(move |_, w, cx| {
                        let _ = owner_cfg.update(cx, |v, cx| {
                            v.open_settings_section(
                                settings::SettingsSection::ExternalApps,
                                w,
                                cx,
                            );
                        });
                    }),
            )
        })
        .into_any_element()
    }
}
