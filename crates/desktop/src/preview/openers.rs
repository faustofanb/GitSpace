//! 统一外部软件与终端打开入口。根据本机探测、用户自定义软件与当前工作区策略
//! 解析每个仓库生效的默认编辑器和默认终端，并通过结构化参数安全启动（无 shell 拼接）。

use super::*;
use gitspace_domain::policy::Policy;
use gitspace_workspace::{
    ExternalApp, ExternalAppKind, ResolvedOpeners, launch_external_app, launch_external_file,
    open_file_in_text_editor, open_file_with_system_default, resolve_repo_openers_with_global,
    reveal_in_file_manager,
};
use std::path::PathBuf;

impl WorkspacePreview {
    /// 按当前仓库路径与工作区策略解析生效的默认编辑器、默认终端和可用软件清单。
    pub(super) fn resolved_openers_for(&self, repo_rel: &str) -> ResolvedOpeners {
        let cfg = self
            .registry
            .as_ref()
            .ok()
            .and_then(|db| db.load_external_apps().ok())
            .unwrap_or_default();
        let global = self
            .registry
            .as_ref()
            .ok()
            .and_then(|db| db.load_global_policy_layer().ok());
        let policy: Option<Policy> = self.session.catalog.active.and_then(|key| {
            self.workspace_db()
                .ok()
                .and_then(|db| db.load_effective_policy_checked(key).ok())
        });
        let features = self.detected_features_for(repo_rel);
        resolve_repo_openers_with_global(
            &cfg,
            policy.as_ref(),
            global.as_ref(),
            repo_rel,
            &features,
        )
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

    /// 按仓库相对路径从绝对检出路径推断所属仓库键（关联工作树优先经 `git_dir` 映射回主仓键，回退取末尾目录名）。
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
                let primary =
                    gitspace_workspace::resolve_checkout_dir(&prof.workspace.root.path, r);
                dir == primary
            }) {
                return repo.relative_path.display().to_string();
            }
            if let Ok(git_dir) = gitspace_workspace::resolve_git_dir(dir) {
                let git_canon = git_dir.canonicalize().ok();
                if let Some(repo) = prof.repositories.iter().find(|r| {
                    let wt_root = r.repo.common.path.join("worktrees");
                    if git_dir.starts_with(&wt_root) || git_dir == r.repo.common.path {
                        return true;
                    }
                    matches!(
                        (&git_canon, wt_root.canonicalize().ok()),
                        (Some(gc), Some(wc)) if gc.starts_with(&wc)
                    ) || matches!(
                        (&git_canon, r.repo.common.path.canonicalize().ok()),
                        (Some(gc), Some(cc)) if gc == &cc
                    )
                }) {
                    return repo.relative_path.display().to_string();
                }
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

    /// 解析任意检出对象的真实磁盘绝对目录（统一覆盖主仓、受管工作树与外部手动工作树）。
    pub(super) fn checkout_dir(
        &self,
        checkout: &gitspace_domain::CheckoutIdentity,
    ) -> Option<PathBuf> {
        let prof = self.session.profile.as_ref()?;
        Some(gitspace_workspace::resolve_checkout_dir(
            &prof.workspace.root.path,
            checkout,
        ))
    }

    /// 获取当前 Git 视图所处检出目录的绝对路径。
    pub(super) fn git_checkout_root(&self) -> Option<PathBuf> {
        let p = self.git.as_ref()?;
        self.checkout_dir(&p.snapshot.checkout)
    }

    /// 获取当前 Git 检出目录的外部打开上下文：`(绝对目录, 主仓策略键, 分支名)`。
    /// 工作树模式下按 `repo` 映射回主仓相对路径键，确保命中主仓配置的默认编辑器与终端策略。
    pub(super) fn git_checkout_open_context(&self) -> Option<(PathBuf, String, Option<String>)> {
        let p = self.git.as_ref()?;
        let cwd = self.checkout_dir(&p.snapshot.checkout)?;
        let rel = self.primary_repo_rel(&p.snapshot.checkout);
        let branch = match &p.snapshot.head {
            gitspace_domain::Head::Branch(name) => Some(name.clone()),
            gitspace_domain::Head::Detached(_) => None,
        };
        Some((cwd, rel, branch))
    }

    /// 校验相对路径安全后拼接为当前 Git 检出目录下的绝对路径。
    pub(super) fn resolve_checkout_path(&self, rel: &Path) -> Option<PathBuf> {
        if !gitspace_domain::history::work_path(rel) {
            return None;
        }
        Some(self.git_checkout_root()?.join(rel))
    }

    /// 以文本编辑器打开脚本或纯文本文件（优先默认编辑器，回退系统文本编辑器 `open -t`，绝不执行脚本）。
    pub(super) fn open_file_in_text_editor_or_default(
        &mut self,
        file: PathBuf,
        repo_rel: &str,
        cx: &mut Context<Self>,
    ) {
        if !file.is_file() {
            self.error = Some(format!("文件不存在 · {}", file.display()));
            cx.notify();
            return;
        }
        let resolved = self.resolved_openers_for(repo_rel);
        if let Some(app) = resolved.editor
            && launch_external_file(&app, &file).is_ok()
        {
            self.error = None;
            self.receipt = Some(format!("已用「{}」打开 · {}", app.name, file.display()));
            cx.notify();
            return;
        }
        match open_file_in_text_editor(&file) {
            Ok(()) => {
                self.error = None;
                self.receipt = Some(format!("已用系统默认文本编辑器打开 · {}", file.display()));
            }
            Err(e) => {
                self.error = Some(format!("外部软件打开失败 · {e}"));
            }
        }
        cx.notify();
    }

    /// 使用默认编辑器、指定外部软件或系统默认应用打开单个文件。
    pub(super) fn open_file_in_external(
        &mut self,
        file: PathBuf,
        repo_rel: &str,
        app_id: Option<&str>,
        system_default: bool,
        cx: &mut Context<Self>,
    ) {
        if system_default {
            match open_file_with_system_default(&file) {
                Ok(()) => {
                    self.error = None;
                    self.receipt = Some(format!("已用系统默认应用打开 · {}", file.display()));
                }
                Err(e) => {
                    self.error = Some(format!("打开文件失败 · {e}"));
                }
            }
            cx.notify();
            return;
        }
        let resolved = self.resolved_openers_for(repo_rel);
        let chosen = if let Some(id) = app_id {
            resolved.available.into_iter().find(|a| a.id == id)
        } else {
            resolved.editor
        };
        if let Some(app) = chosen {
            match launch_external_file(&app, &file) {
                Ok(()) => {
                    self.error = None;
                    self.receipt = Some(format!("已用「{}」打开 · {}", app.name, file.display()));
                }
                Err(e) => {
                    self.error = Some(format!("打开文件失败 · {e}"));
                }
            }
        } else if app_id.is_none() {
            match open_file_with_system_default(&file) {
                Ok(()) => {
                    self.error = None;
                    self.receipt = Some(format!(
                        "未配置默认编辑器，已用系统默认应用打开 · {}",
                        file.display()
                    ));
                }
                Err(e) => {
                    self.error = Some(format!("打开文件失败 · {e}"));
                }
            }
        } else {
            self.error = Some("未找到所选外部软件，请前往「设置 → 外部软件与终端」确认。".into());
        }
        cx.notify();
    }

    /// 在访达中显示文件或目录；若原文件已删除则回退打开最近的已存在祖先目录（不超过检出根目录）。
    pub(super) fn reveal_path_in_finder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if path.exists() || path.symlink_metadata().is_ok() {
            match reveal_in_file_manager(&path) {
                Ok(()) => {
                    self.error = None;
                    self.receipt = Some(format!("已在访达中显示 · {}", path.display()));
                }
                Err(e) => {
                    self.error = Some(format!("无法打开访达 · {e}"));
                }
            }
            cx.notify();
            return;
        }
        let root = self.git_checkout_root();
        let mut cursor = path.parent();
        let fallback = loop {
            let Some(dir) = cursor else {
                break None;
            };
            if let Some(r) = &root
                && !dir.starts_with(r)
            {
                break None;
            }
            if dir.is_dir() {
                break Some(dir.to_path_buf());
            }
            cursor = dir.parent();
        };
        if let Some(dir) = fallback {
            match reveal_in_file_manager(&dir) {
                Ok(()) => {
                    self.error = None;
                    self.receipt = Some(format!(
                        "原文件已不存在，已在访达中打开所在目录 · {}",
                        dir.display()
                    ));
                }
                Err(e) => {
                    self.error = Some(format!("无法打开访达 · {e}"));
                }
            }
        } else {
            self.error = Some(format!("路径及所在目录均不存在 · {}", path.display()));
        }
        cx.notify();
    }

    /// 在默认终端打开文件所在目录或指定目录；目录不存在时回退至最近的已存在祖先目录。
    pub(super) fn open_parent_in_terminal(
        &mut self,
        target: PathBuf,
        is_dir: bool,
        repo_rel: &str,
        branch: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let initial = if is_dir {
            target
        } else {
            target.parent().map(Path::to_path_buf).unwrap_or(target)
        };
        let root = self.git_checkout_root();
        let dir = if initial.is_dir() {
            initial
        } else {
            let mut cursor = initial.parent();
            let mut found = None;
            while let Some(d) = cursor {
                if let Some(r) = &root
                    && !d.starts_with(r)
                {
                    break;
                }
                if d.is_dir() {
                    found = Some(d.to_path_buf());
                    break;
                }
                cursor = d.parent();
            }
            found.or(root).unwrap_or(initial)
        };
        self.open_path_in_external(dir, repo_rel, branch, None, true, cx);
    }

    /// 统一写入系统剪贴板并给出底部状态栏回执。
    pub(super) fn copy_with_receipt(
        &mut self,
        text: String,
        receipt: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.error = None;
        self.receipt = Some(receipt.into());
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
        let owner = cx.weak_entity();
        let btn = Button::new(id)
            .when(compact, |b| b.xsmall().ghost())
            .when(!compact, |b| b.small().outline())
            .icon(shell::icon("external-link").size(px(13.)))
            .when(!compact, |b| b.label("打开方式"))
            .tooltip("用第三方软件或终端打开此目录");
        btn.dropdown_menu(move |mut menu, _, cx| {
            // 仅在真正展开菜单时按需解析，避免 Git/运维视图每次 render 执行磁盘 stat 与 JSON 读取。
            let resolved = owner
                .read_with(cx, |v, _| v.resolved_openers_for(&repo_rel))
                .unwrap_or_default();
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
                            v.open_settings_section(settings::SettingsSection::ExternalApps, w, cx);
                        });
                    }),
            )
        })
        .into_any_element()
    }
}
