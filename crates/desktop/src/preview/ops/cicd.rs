//! 本地与远端一体化 CI/CD 工作台。支持按仓库独立配置构建命令、产物路径与发布目标，
//! 支持每个仓库自由选取「主检出 / 任务工作树 / 任意本地分支（隔离构建）」，
//! 具备 5 阶段状态进度、Dry-Run 预演、全构建闸门、流式日志与最近运行历史。

use super::*;
use gitspace_application::Registry;
use gitspace_workspace::{
    CdToolOverrides, CheckoutOption, CicdEvent, CicdResources, CicdRunContext, CicdRunMode,
    CicdRunRecord, CicdSource, CicdTargetRequest, CicdWorkspaceConfig, DeployEnv, DeployStage,
    DirtyBranchPolicy, EnvServerCredentials, EnvServerPreview, MiseTasksSnapshot, ParsedBashScript,
    RemoteOpKind, ServerSshConfig, SshAuthMode, TargetRunRecord, TargetStage,
    discover_bash_deploy_scripts, discover_mise_tasks, effective_deploy_stage,
    execute_cicd_run_with_context, extract_cicd_config_from_deploy_dir, format_bytes,
    load_env_from_conf, normalize_conf_prefix, read_log_tail_lines, reconcile_cicd_targets,
    resolve_build_plan, resolve_deploy_plan, resolve_env_server_preview, seed_cicd_targets,
    sync_env_to_conf, validate_server_ssh_config,
};
use gpui_kit::component::{
    checkbox::Checkbox,
    hover_card::HoverCard,
    input::{Input, InputState},
    progress::ProgressCircle,
    scroll::{Scrollbar, ScrollbarMode},
    shimmer::ShimmerText,
    switch::Switch,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// 单个仓库可选的检出目录与全部本地分支快照。
#[derive(Clone, Debug, Default)]
pub(in crate::preview) struct RepoSourceChoices {
    pub(super) repo_root: PathBuf,
    pub(in crate::preview) checkouts: Vec<CheckoutOption>,
    pub(super) branches: Vec<String>,
}

/// CI/CD 子视图模式（本地流水线 / 远端流水线）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CicdTab {
    #[default]
    Local,
    Remote,
}

/// 单个仓库日志视图中的阶段选择。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RepoLogStage {
    Build,
    Upload,
    Cd,
}

impl RepoLogStage {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Build => "构建",
            Self::Upload => "上传",
            Self::Cd => "CD",
        }
    }

    pub(super) fn menu_label(self) -> &'static str {
        match self {
            Self::Build => "构建日志",
            Self::Upload => "上传日志",
            Self::Cd => "CD 部署日志",
        }
    }

    pub(super) fn path_for(self, rec: &TargetRunRecord) -> Option<&str> {
        match self {
            Self::Build => rec.build_log_path.as_deref(),
            Self::Upload => rec.upload_log_path.as_deref(),
            Self::Cd => rec.cd_log_path.as_deref(),
        }
    }
}

/// 右侧日志区当前激活的视图标签（总日志或按仓库聚合的单标签）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum LogViewTab {
    #[default]
    Summary,
    Repo(String),
}

/// 本区本地 CI/CD 运行时状态（严格隔离在单一工作区内）。
pub(in crate::preview) struct CicdState {
    pub(super) tab: CicdTab,
    pub(in crate::preview) config: CicdWorkspaceConfig,
    pub(in crate::preview) active_env: usize,
    /// 各仓库当前选中的打包部署源码来源（键：`repo_rel`）。
    pub(super) sources: BTreeMap<String, CicdSource>,
    /// 各仓库可切换的工作树与本地分支清单（键：`repo_rel`）。
    pub(in crate::preview) choices: BTreeMap<String, RepoSourceChoices>,
    /// 当前勾选的主目标 ID 集合。
    pub(super) selected: BTreeSet<String>,
    /// 当前勾选附属产物的目标 ID 集合。
    pub(super) extras: BTreeSet<String>,
    /// 正在运行或最近一次查看的运行记录。
    pub(in crate::preview) live_targets: Vec<TargetRunRecord>,
    pub(super) live_logs: Vec<String>,
    pub(super) active_run: Option<CicdRunRecord>,
    pub(in crate::preview) runs: Vec<CicdRunRecord>,
    /// 静态发现的外部独立 Bash CI/CD 脚本列表。
    pub(in crate::preview) bash_scripts: Vec<ParsedBashScript>,
    /// 本地 `mise` 任务扫描快照（打开「流水线」编排弹窗时按需刷新）。
    pub(in crate::preview) mise_tasks: MiseTasksSnapshot,
    /// 各环境对应的非敏感服务器部署目标预览缓存（与 `config.environments` 等长）。
    pub(in crate::preview) env_previews: Vec<Option<EnvServerPreview>>,
    /// 日志区当前展示的标签（总日志或单个仓库标签）。
    pub(super) log_tab: LogViewTab,
    /// 当前日志栏打开的仓库目标 ID 顺序列表。
    pub(super) open_log_repos: Vec<String>,
    /// 用户主动关闭的仓库目标 ID（同步时不会强行重开，点击「看日志」或 `+` 可重开）。
    pub(super) closed_log_repos: BTreeSet<String>,
    /// 各仓库手动锁定的日志阶段；`None` 表示自动跟随最新阶段。
    pub(super) repo_log_stages: BTreeMap<String, Option<RepoLogStage>>,
    /// 当前分目标日志标签读取的日志尾部行。
    pub(super) tab_log_lines: Vec<String>,
    /// 执行日志容器滚动句柄。
    pub(super) log_scroll: ScrollHandle,
    /// 执行日志是否自动跟随最新行。
    pub(super) log_follow: bool,
    /// 刚触发程序化跳底或切页时置位，避免下一帧误判为用户手动拉离底部。
    pub(super) log_just_jumped: bool,
    /// 远端运维输出框滚动句柄。
    pub(super) remote_ops_scroll: ScrollHandle,
    /// 用户手动拖拽调整后的摘要/态势区高度（px）；`None` 时按编排/战情模式自动取默认高度。
    pub(in crate::preview) summary_height: Option<f32>,
    /// 当前正在拖拽日志分栏分割线时的起始 `(mouse_y, start_summary_h)`。
    pub(in crate::preview) dragging_log_split: Option<(f32, f32)>,
    /// 是否将日志区最大化（隐藏上方摘要面板）。
    pub(super) log_maximized: bool,
    /// 服务器运维台抽屉当前标签（0 状态 / 1 备份与回滚 / 2 服务日志 / 3 快捷启停）。
    pub(super) remote_ops_tab: u8,
    /// 服务器运维台当前选中模块（`jar` / `frontend` / `service`）。
    pub(super) remote_ops_module: String,
    /// 服务器运维台当前输入的目标名或版本号。
    pub(super) remote_ops_target: String,
    /// 服务器运维台最近一次脱敏且去除 ANSI 控制符的输出行。
    pub(super) remote_ops_output: Vec<String>,
    /// 服务器运维台当前是否正在执行远端命令。
    pub(super) remote_ops_busy: bool,
    /// 服务器运维台最近一次远端命令退出码。
    pub(super) remote_ops_exit: Option<i32>,
    pub(in crate::preview) war_room: bool,
    pub(in crate::preview) running: bool,
    /// 用户是否已点击「立即中止」，用于防止重复点击并即时呈现中止中反馈。
    pub(super) cancelling: bool,
    pub(super) cancel: Option<Arc<AtomicBool>>,
}

/// `CicdState::scan` 返回的只读扫描结果元组。
pub(super) type CicdScanOutput = (
    CicdWorkspaceConfig,
    BTreeMap<String, RepoSourceChoices>,
    Vec<CicdRunRecord>,
    Vec<ParsedBashScript>,
);

impl CicdState {
    /// 在后台只读扫描本区已登记仓库的 CI/CD 配置、工作树、本地分支、运行记录与外部 Bash 脚本。
    pub(super) fn scan(
        db: &LocalRegistry,
        catalog: &gitspace_application::Catalog,
        key: WorkspaceKey,
    ) -> io::Result<CicdScanOutput> {
        let entry = catalog.find(key)?;
        let profile = db.read(entry)?;
        let policy: Option<gitspace_domain::policy::Policy> = db
            .read_policy_draft_text(key)
            .ok()
            .and_then(|s| LocalRegistry::parse_policy(&s).ok());
        let port = LocalWorkspace::new(db.clone(), catalog.clone());
        let mut repo_pairs = Vec::new();
        let mut choices = BTreeMap::new();
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            let display = crate::preview::format_repo_display(&entry.root.path, &co.relative_path);
            let root = entry.root.path.join(&co.relative_path);
            repo_pairs.push((rel.clone(), root.clone()));
            let checkouts = port.repo_checkout_options(co).unwrap_or_else(|_| {
                vec![CheckoutOption {
                    label: format!("主检出 · {display}"),
                    path: root.clone(),
                    branch: "当前".into(),
                    is_primary: true,
                }]
            });
            let branches = port.repo_local_branches(co).unwrap_or_default();
            choices.insert(
                rel,
                RepoSourceChoices {
                    repo_root: root,
                    checkouts,
                    branches,
                },
            );
        }
        let raw_cfg = db.load_cicd_config(key).unwrap_or_default();
        let cfg = if raw_cfg.targets.is_empty() {
            seed_cicd_targets(&entry.root.path, &repo_pairs, policy.as_ref())
        } else {
            reconcile_cicd_targets(raw_cfg, &entry.root.path, &repo_pairs, policy.as_ref())
        };
        let runs = db.load_cicd_runs(key).unwrap_or_default();
        let scripts = discover_bash_deploy_scripts(&entry.root.path, &cfg.external_bash_scripts);
        Ok((cfg, choices, runs, scripts))
    }

    /// 构造新建状态并保留合理的默认选中与源码来源。
    pub(super) fn new(
        config: CicdWorkspaceConfig,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
        bash_scripts: Vec<ParsedBashScript>,
        dismissed_run_id: Option<&str>,
        _cx: &mut Context<WorkspacePreview>,
    ) -> Self {
        let mut sources = BTreeMap::new();
        let mut selected = BTreeSet::new();
        let mut extras = BTreeSet::new();
        for t in &config.targets {
            if t.enabled {
                selected.insert(t.id.clone());
            }
            if t.extra_enabled {
                extras.insert(t.id.clone());
            }
            if let Some(ch) = choices.get(&t.repo_rel)
                && let Some(first) = ch.checkouts.first()
            {
                sources.insert(
                    t.repo_rel.clone(),
                    CicdSource::CurrentCheckout {
                        path: first.path.clone(),
                        label: first.label.clone(),
                    },
                );
            }
        }
        let hide_latest = dismissed_run_id
            .zip(runs.first())
            .is_some_and(|(d, r)| d == r.run_id);
        let active_run = if hide_latest {
            None
        } else {
            runs.first().cloned()
        };
        let live_targets = active_run
            .as_ref()
            .map(|r| r.targets.clone())
            .unwrap_or_default();
        let live_logs = active_run
            .as_ref()
            .map(|r| r.log_tail.clone())
            .unwrap_or_default();
        let env_previews = config
            .environments
            .iter()
            .map(resolve_env_server_preview)
            .collect();
        let mut st = Self {
            tab: CicdTab::Local,
            config,
            active_env: 0,
            sources,
            choices,
            selected,
            extras,
            live_targets,
            live_logs,
            active_run,
            runs,
            bash_scripts,
            mise_tasks: MiseTasksSnapshot::default(),
            env_previews,
            log_tab: LogViewTab::Summary,
            open_log_repos: Vec::new(),
            closed_log_repos: BTreeSet::new(),
            repo_log_stages: BTreeMap::new(),
            tab_log_lines: Vec::new(),
            log_scroll: ScrollHandle::new(),
            log_follow: true,
            log_just_jumped: false,
            remote_ops_scroll: ScrollHandle::new(),
            summary_height: None,
            dragging_log_split: None,
            log_maximized: false,
            remote_ops_tab: 0,
            remote_ops_module: "jar".into(),
            remote_ops_target: String::new(),
            remote_ops_output: Vec::new(),
            remote_ops_busy: false,
            remote_ops_exit: None,
            war_room: false,
            running: false,
            cancelling: false,
            cancel: None,
        };
        st.sync_open_log_repos();
        st
    }

    /// 重新载入时保留用户当前已选的来源与勾选。
    pub(super) fn merge_refresh(
        &mut self,
        config: CicdWorkspaceConfig,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
        bash_scripts: Vec<ParsedBashScript>,
    ) {
        self.config = config;
        self.choices = choices;
        self.bash_scripts = bash_scripts;
        if self.active_env >= self.config.environments.len() {
            self.active_env = 0;
        }
        let valid_ids: BTreeSet<_> = self.config.targets.iter().map(|t| t.id.clone()).collect();
        self.selected.retain(|id| valid_ids.contains(id));
        self.extras.retain(|id| valid_ids.contains(id));
        for t in &self.config.targets {
            if !self.sources.contains_key(&t.repo_rel)
                && let Some(ch) = self.choices.get(&t.repo_rel)
                && let Some(first) = ch.checkouts.first()
            {
                self.sources.insert(
                    t.repo_rel.clone(),
                    CicdSource::CurrentCheckout {
                        path: first.path.clone(),
                        label: first.label.clone(),
                    },
                );
            }
        }
        if !self.running {
            self.runs = runs;
        }
        self.refresh_env_previews();
    }

    /// 刷新各环境的非敏感服务器部署目标预览缓存。
    pub(super) fn refresh_env_previews(&mut self) {
        self.env_previews = self
            .config
            .environments
            .iter()
            .map(resolve_env_server_preview)
            .collect();
    }

    /// 返回当前活动环境的非敏感服务器部署目标预览。
    pub(super) fn current_env_preview(&self) -> Option<&EnvServerPreview> {
        self.env_previews
            .get(self.active_env)
            .and_then(|o| o.as_ref())
    }

    /// 返回当前活动环境引用。
    pub(in crate::preview) fn current_env(&self) -> Option<&DeployEnv> {
        self.config.environments.get(self.active_env)
    }

    /// 同步打开的仓库日志标签（自动纳入新生成日志的目标，尊重用户手动关闭集合）。
    pub(super) fn sync_open_log_repos(&mut self) {
        let valid_ids: BTreeSet<&str> = self
            .live_targets
            .iter()
            .filter(|r| target_has_any_log(r))
            .map(|r| r.id.as_str())
            .collect();
        self.open_log_repos
            .retain(|id| valid_ids.contains(id.as_str()));
        self.closed_log_repos
            .retain(|id| valid_ids.contains(id.as_str()));
        for rec in &self.live_targets {
            if target_has_any_log(rec)
                && !self.closed_log_repos.contains(&rec.id)
                && !self.open_log_repos.iter().any(|x| x == &rec.id)
            {
                self.open_log_repos.push(rec.id.clone());
            }
        }
        if let LogViewTab::Repo(ref active_id) = self.log_tab
            && !self.open_log_repos.iter().any(|x| x == active_id)
        {
            self.log_tab = LogViewTab::Summary;
            self.tab_log_lines.clear();
        }
    }

    /// 清空全部仓库日志标签状态并切回「总日志」。
    pub(super) fn reset_log_tabs(&mut self) {
        self.log_tab = LogViewTab::Summary;
        self.tab_log_lines.clear();
        self.open_log_repos.clear();
        self.closed_log_repos.clear();
        self.repo_log_stages.clear();
    }

    /// 计算当前激活仓库日志标签实际生效的 `(target_id, 阶段, 日志文件路径)`。
    pub(super) fn resolved_active_log_source(&self) -> Option<(String, RepoLogStage, String)> {
        let LogViewTab::Repo(ref id) = self.log_tab else {
            return None;
        };
        let rec = self.live_targets.iter().find(|r| &r.id == id)?;
        let pinned = self.repo_log_stages.get(id).copied().flatten();
        resolve_repo_log_stage(rec, pinned).map(|(stage, path)| (id.clone(), stage, path))
    }

    /// 重新加载指定仓库标签对应阶段的日志内容并跳到底部跟随。
    fn reload_repo_log_lines(&mut self, target_id: &str) {
        if let Some(rec) = self.live_targets.iter().find(|r| r.id == target_id) {
            let pinned = self.repo_log_stages.get(target_id).copied().flatten();
            if let Some((stage, path)) = resolve_repo_log_stage(rec, pinned) {
                self.tab_log_lines = read_log_tail_lines(Path::new(&path), 1500)
                    .unwrap_or_else(|e| vec![format!("读取{}日志失败 · {e}", stage.label())]);
            } else {
                self.tab_log_lines.clear();
            }
        } else {
            self.tab_log_lines.clear();
        }
        self.log_follow = true;
        self.log_just_jumped = true;
        self.log_scroll.scroll_to_bottom();
    }

    /// 打开并聚焦指定仓库日志标签；`stage_override` 为 `Some` 时锁定该阶段，为 `None` 时保留现有偏好（默认自动最新）。
    pub(super) fn open_repo_log_tab(
        &mut self,
        target_id: &str,
        stage_override: Option<RepoLogStage>,
    ) {
        self.closed_log_repos.remove(target_id);
        if !self.open_log_repos.iter().any(|x| x == target_id) {
            self.open_log_repos.push(target_id.to_owned());
        }
        if let Some(stage) = stage_override {
            self.repo_log_stages
                .insert(target_id.to_owned(), Some(stage));
        }
        self.log_tab = LogViewTab::Repo(target_id.to_owned());
        self.reload_repo_log_lines(target_id);
    }

    /// 设置指定仓库的阶段显示模式（`None` = 自动跟随最新阶段），并刷新当前视图。
    pub(super) fn set_repo_log_stage(&mut self, target_id: &str, pinned: Option<RepoLogStage>) {
        self.closed_log_repos.remove(target_id);
        if !self.open_log_repos.iter().any(|x| x == target_id) {
            self.open_log_repos.push(target_id.to_owned());
        }
        self.repo_log_stages.insert(target_id.to_owned(), pinned);
        self.log_tab = LogViewTab::Repo(target_id.to_owned());
        self.reload_repo_log_lines(target_id);
    }

    /// 关闭指定仓库日志标签；若关闭的是当前激活标签则平滑切换到相邻标签或「总日志」。
    pub(super) fn close_repo_log_tab(&mut self, target_id: &str) {
        let Some(pos) = self.open_log_repos.iter().position(|x| x == target_id) else {
            return;
        };
        self.open_log_repos.remove(pos);
        self.closed_log_repos.insert(target_id.to_owned());
        if self.log_tab == LogViewTab::Repo(target_id.to_owned()) {
            let next_id = self
                .open_log_repos
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|p| self.open_log_repos.get(p)))
                .cloned();
            if let Some(nid) = next_id {
                self.log_tab = LogViewTab::Repo(nid.clone());
                self.reload_repo_log_lines(&nid);
            } else {
                self.log_tab = LogViewTab::Summary;
                self.tab_log_lines.clear();
                self.log_follow = true;
                self.log_just_jumped = true;
                self.log_scroll.scroll_to_bottom();
            }
        }
    }

    /// 重新打开所有已有日志文件的仓库标签。
    pub(super) fn reopen_all_log_repos(&mut self) {
        self.closed_log_repos.clear();
        self.sync_open_log_repos();
    }

    /// 关闭全部仓库日志标签并回到「总日志」。
    pub(super) fn close_all_log_repos(&mut self) {
        for id in self.open_log_repos.drain(..) {
            self.closed_log_repos.insert(id);
        }
        self.log_tab = LogViewTab::Summary;
        self.tab_log_lines.clear();
        self.log_follow = true;
        self.log_just_jumped = true;
        self.log_scroll.scroll_to_bottom();
    }

    /// 构造本次待执行的目标请求（若传入 `only_ids` 则仅包含失败重试子集）。
    fn build_requests(&self, only_ids: Option<&BTreeSet<String>>) -> Vec<CicdTargetRequest> {
        let mut reqs = Vec::new();
        for t in &self.config.targets {
            let pick = match only_ids {
                Some(set) => set.contains(&t.id),
                None => self.selected.contains(&t.id),
            };
            if !pick {
                continue;
            }
            let Some(ch) = self.choices.get(&t.repo_rel) else {
                continue;
            };
            let source = self.sources.get(&t.repo_rel).cloned().or_else(|| {
                ch.checkouts.first().map(|c| CicdSource::CurrentCheckout {
                    path: c.path.clone(),
                    label: c.label.clone(),
                })
            });
            let Some(source) = source else { continue };
            let include_extra = self.extras.contains(&t.id) && t.extra_label.is_some();
            reqs.push(CicdTargetRequest {
                config: t.clone(),
                repo_root: ch.repo_root.clone(),
                source,
                include_extra,
                explicit_artifact: None,
            });
        }
        reqs
    }
}

/// 阶段徽章颜色映射。
pub(in crate::preview) fn stage_tone(stage: TargetStage) -> shell::Tone {
    match stage {
        TargetStage::Passed => shell::Tone::Success,
        TargetStage::Failed => shell::Tone::Danger,
        TargetStage::Building
        | TargetStage::Uploading
        | TargetStage::Uploaded
        | TargetStage::Deploying
        | TargetStage::Preflight
        | TargetStage::Verifying => shell::Tone::Primary,
        TargetStage::Cancelled | TargetStage::Skipped => shell::Tone::Warning,
        TargetStage::Pending => shell::Tone::Neutral,
    }
}

/// 切分空格参数（保留引号内空格的极简实现，不经 shell 执行）。
pub(super) fn split_argv_pub(raw: &str) -> Vec<String> {
    split_argv(raw)
}

/// 切分空格参数（保留引号内空格的极简实现，不经 shell 执行）。
fn split_argv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl WorkspacePreview {
    /// 从设置页或其他入口直达「运维 → CI/CD」。
    pub(in crate::preview) fn open_ops_cicd(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ops) = &mut self.ops {
            ops.mode = Mode::Pipelines;
            ops.cicd.tab = CicdTab::Local;
            self.set_active_view(PrimaryView::Ops, cx);
            cx.notify();
            return;
        }
        self.open_ops_with_mode(Mode::Pipelines, w, cx);
    }

    /// 调用系统原生文件/目录选择窗口，并将选中的路径回填至指定输入框。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn pick_path_into_input(
        &self,
        input: Entity<InputState>,
        files: bool,
        directories: bool,
        prompt: &'static str,
        base_strip: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            let picked = picker.await;
            let _ = cx.update(|w, cx| {
                if let Ok(Ok(Some(paths))) = picked
                    && let Some(path) = paths.into_iter().next()
                {
                    let display = if let Some(ref base) = base_strip
                        && let Ok(rel) = path.strip_prefix(base)
                    {
                        rel.display().to_string()
                    } else {
                        path.display().to_string()
                    };
                    input.update(cx, |s, cx| s.set_value(display, w, cx));
                    let _ = owner.update(cx, |_, cx| cx.notify());
                }
            });
        })
        .detach();
    }

    /// 打开保存当前工作区 CI/CD 配置。
    pub(in crate::preview) fn persist_cicd_config(&mut self, msg: &str, cx: &mut Context<Self>) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        ops.cicd.refresh_env_previews();
        let key = ops.key;
        let cfg = ops.cicd.config.clone();
        match db.save_cicd_config(key, &cfg) {
            Ok(()) => {
                self.error = None;
                self.receipt = Some(msg.to_owned());
            }
            Err(e) => {
                self.error = Some(format!("保存 CI/CD 配置失败 · {e}"));
            }
        }
        cx.notify();
    }

    /// 一键重探所有已登记仓库清单（保留已配好的环境与未清空的自定义命令）。
    fn rescan_cicd_targets(&mut self, cx: &mut Context<Self>) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        let key = ops.key;
        let Ok(entry) = self.session.catalog.find(key) else {
            return;
        };
        let policy: Option<gitspace_domain::policy::Policy> = db
            .read_policy_draft_text(key)
            .ok()
            .and_then(|s| LocalRegistry::parse_policy(&s).ok());
        let repo_pairs: Vec<(String, PathBuf)> = ops
            .cicd
            .choices
            .iter()
            .map(|(rel, ch)| (rel.clone(), ch.repo_root.clone()))
            .collect();
        let fresh = seed_cicd_targets(&entry.root.path, &repo_pairs, policy.as_ref());
        let old_cfg = ops.cicd.config.clone();
        ops.cicd.config = CicdWorkspaceConfig {
            schema_version: 1,
            environments: if old_cfg.environments.is_empty() {
                fresh.environments
            } else {
                old_cfg.environments
            },
            targets: fresh.targets,
            resources: old_cfg.resources,
            log_dir: old_cfg.log_dir,
            artifact_dir: old_cfg.artifact_dir,
            deploy_repos_root: old_cfg.deploy_repos_root,
            keep_runs: old_cfg.keep_runs,
            keep_logs: old_cfg.keep_logs,
            cache_enabled: old_cfg.cache_enabled,
            pull_before_primary_build: old_cfg.pull_before_primary_build,
            fail_fast: old_cfg.fail_fast,
            dirty_branch_policy: old_cfg.dirty_branch_policy,
            external_bash_scripts: old_cfg.external_bash_scripts,
            toolchain: old_cfg.toolchain,
            enforce_backend_before_frontend: old_cfg.enforce_backend_before_frontend,
        };
        ops.cicd.bash_scripts =
            discover_bash_deploy_scripts(&entry.root.path, &ops.cicd.config.external_bash_scripts);
        ops.cicd.mise_tasks = discover_mise_tasks(&entry.root.path, &ops.cicd.config.toolchain);
        self.persist_cicd_config("已按当前仓库清单重新探测构建目标与外部脚本", cx);
    }

    /// 从当前工作区 `deploy/` 中的 `.conf`、脚本与锁定清单自动提取非密 CI/CD 配置。
    fn extract_deploy_config(&mut self, cx: &mut Context<Self>) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(ops) = &mut self.ops else { return };
        let mut cur_branches = BTreeMap::new();
        for (rel, ch) in &ops.cicd.choices {
            if let Some(br) = ch
                .checkouts
                .iter()
                .find(|c| c.is_primary)
                .map(|c| c.branch.clone())
                .filter(|b| !b.is_empty() && b != "当前" && b != "游离")
            {
                cur_branches.insert(rel.clone(), br);
            }
        }
        let summary =
            extract_cicd_config_from_deploy_dir(&ws_root, &mut ops.cicd.config, &cur_branches);
        ops.cicd.bash_scripts =
            discover_bash_deploy_scripts(&ws_root, &ops.cicd.config.external_bash_scripts);
        let msg = format!(
            "已提取部署配置：更新环境 {} 个、目标 {} 个（CD 规则 {} 个）、锁定清单 {} 条（未写入任何密码）",
            summary.environments_updated,
            summary.targets_updated,
            summary.cd_targets_updated,
            summary.lock_entries_found
        );
        self.persist_cicd_config(&msg, cx);
    }

    /// 弹出确认对话框，明确列出目标环境、每个仓库的实际源码来源、脏状态与风险。
    fn confirm_cicd_run(
        &mut self,
        mode: CicdRunMode,
        only_ids: Option<BTreeSet<String>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &self.ops else { return };
        if ops.cicd.running {
            return;
        }
        let Some(env) = ops.cicd.current_env().cloned() else {
            self.error = Some("请先配置至少一个部署环境".into());
            cx.notify();
            return;
        };
        let mut requests = ops.cicd.build_requests(only_ids.as_ref());
        if requests.is_empty() {
            self.error = Some("请至少勾选一个仓库目标".into());
            cx.notify();
            return;
        }
        let target_refs: Vec<_> = requests.iter().map(|r| &r.config).collect();
        if let Err(msg) = resolve_build_plan(
            &target_refs,
            ops.cicd.config.enforce_backend_before_frontend,
        ) {
            self.error = Some(msg);
            cx.notify();
            return;
        }
        let deploy_plan = match resolve_deploy_plan(
            &target_refs,
            ops.cicd.config.enforce_backend_before_frontend,
        ) {
            Ok(p) => p,
            Err(msg) => {
                self.error = Some(msg);
                cx.notify();
                return;
            }
        };
        let ordered_requests: Vec<_> = deploy_plan
            .ordered_indices
            .iter()
            .map(|&idx| requests[idx].clone())
            .collect();
        let wave_count = deploy_plan.waves.len();
        let enforce_be_first = ops.cicd.config.enforce_backend_before_frontend;
        requests = ordered_requests;
        let is_real_deploy = matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly);
        if is_real_deploy && ops.manual {
            self.error =
                Some("当前处于人工验收保护期，已拦截真实发布（可使用预演或仅构建）".into());
            cx.notify();
            return;
        }
        let owner = cx.weak_entity();
        let title = if env.production && is_real_deploy {
            format!("确认正式环境{} · {}", mode.label(), env.name)
        } else {
            format!("确认{} · {}", mode.label(), env.name)
        };
        let any_pull_primary = mode != CicdRunMode::DeployOnly
            && requests.iter().any(|r| {
                matches!(r.source, CicdSource::CurrentCheckout { .. })
                    && r.config
                        .should_pull_primary(ops.cicd.config.pull_before_primary_build)
                    && ops
                        .cicd
                        .choices
                        .get(&r.config.repo_rel)
                        .and_then(|c| c.checkouts.iter().find(|co| co.is_primary))
                        .is_some_and(|co| match &r.source {
                            CicdSource::CurrentCheckout { path, .. } => path == &co.path,
                            _ => false,
                        })
            });
        let desc = if env.production && is_real_deploy {
            if any_pull_primary {
                "即将向正式环境执行发布，标记「构建前拉取远程」的主检出将先执行 ff-only 拉取，任一目标失败将阻断全部发布。"
            } else {
                "即将向正式环境执行发布，任一目标构建或上传失败将阻断全部发布。请逐仓核对源码来源（工作树或本地分支）。"
            }
        } else if mode == CicdRunMode::DryRun {
            if any_pull_primary {
                "仅执行配置、0600 权限、分支/工作树与已有制品校验（主检出仅做远程拉取预检，不改写代码），不执行耗时构建或真实上传。"
            } else {
                "仅执行配置、0600 权限、分支/工作树与已有制品校验，并透传预演参数，不执行耗时构建或真实上传。"
            }
        } else if mode == CicdRunMode::BuildOnly {
            if any_pull_primary {
                "标记「构建前拉取远程」的主检出将先执行 ff-only 拉取（脏工作区或分叉将安全拦截），再按资源预算构建并校验制品。"
            } else {
                "按本机并发与堆内存预算在选定工作树或临时隔离分支目录内构建并校验制品，不触发发布。"
            }
        } else if mode == CicdRunMode::DeployOnly {
            "跳过编译构建，直接校验既有制品后按编排顺序执行并发上传与串行远端部署。"
        } else if any_pull_primary {
            "按五段式流水线顺序执行：预检（含主检出 ff-only 拉取） → 依赖构建 → 制品校验 → 并发上传 → 拓扑串行发布。"
        } else {
            "按五段式流水线顺序执行：预检 → 依赖构建 → 制品校验 → 并发上传 → 拓扑串行发布。"
        };
        let summary: Vec<(String, String, bool, bool)> = requests
            .iter()
            .enumerate()
            .map(|(order_idx, r)| {
                let extra = if r.include_extra {
                    format!(
                        " + {}",
                        r.config.extra_label.as_deref().unwrap_or("附属产物")
                    )
                } else {
                    String::new()
                };
                let will_pull_primary = mode != CicdRunMode::DeployOnly
                    && r.config
                        .should_pull_primary(ops.cicd.config.pull_before_primary_build)
                    && ops
                        .cicd
                        .choices
                        .get(&r.config.repo_rel)
                        .and_then(|c| c.checkouts.iter().find(|co| co.is_primary))
                        .is_some_and(|co| match &r.source {
                            CicdSource::CurrentCheckout { path, .. } => path == &co.path,
                            _ => false,
                        });
                let stage_tag = effective_deploy_stage(&r.config).short_label();
                (
                    format!(
                        "#{} · {} · {}{extra}",
                        order_idx + 1,
                        stage_tag,
                        r.config.label
                    ),
                    r.source.label(),
                    matches!(
                        r.source,
                        CicdSource::LocalBranch { .. }
                            | CicdSource::DevBranchLatest { .. }
                            | CicdSource::SelectiveReleaseBranch { .. }
                    ),
                    will_pull_primary,
                )
            })
            .collect();
        let env_preview = ops.cicd.current_env_preview().cloned();
        let is_prod_deploy = env.production && is_real_deploy;
        let fail_fast = ops.cicd.config.fail_fast;
        let any_discard_dirty = requests.iter().any(|r| {
            r.config
                .effective_dirty_policy(ops.cicd.config.dirty_branch_policy)
                == DirtyBranchPolicy::DiscardAndContinue
        });
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let owner = owner.clone();
            let reqs = requests.clone();
            let env = env.clone();
            let target_card = if mode != CicdRunMode::BuildOnly {
                let mut rows: Vec<(&'static str, String)> = Vec::new();
                if let Some(ref pv) = env_preview {
                    let s = &pv.server;
                    rows.push((
                        "目标服务器",
                        format!(
                            "{}@{}:{}（{}{}）",
                            s.user.trim(),
                            s.host.trim(),
                            s.port,
                            s.auth_mode.label(),
                            if s.use_sudo { " + sudo" } else { "" }
                        ),
                    ));
                    rows.push(("上传目录", s.remote_upload_dir.clone()));
                    if !s.remote_app_dir.trim().is_empty() {
                        rows.push(("应用目录", s.remote_app_dir.clone()));
                    }
                    let use_local = pv.from_conf_fallback
                        && env
                            .deploy_script
                            .as_deref()
                            .is_some_and(|x| !x.trim().is_empty());
                    if use_local {
                        rows.push((
                            "执行脚本",
                            format!("本地脚本 · {}", env.deploy_script.as_deref().unwrap_or("-")),
                        ));
                    } else if !s.remote_script.trim().is_empty() {
                        rows.push((
                            "执行脚本",
                            format!(
                                "{} {}",
                                s.remote_script.trim(),
                                s.remote_script_args.join(" ")
                            )
                            .trim()
                            .to_owned(),
                        ));
                    }
                    if let Some(ref cp) = pv.conf_path {
                        rows.push(("凭据文件", cp.clone()));
                    }
                } else if let Some(ref ls) = env.deploy_script
                    && !ls.trim().is_empty()
                {
                    rows.push(("本地脚本", ls.clone()));
                } else {
                    rows.push(("部署目标", "尚未配置服务器或发布脚本".into()));
                }
                let mut card = v_flex()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.3))
                    .overflow_hidden();
                for (ridx, (k, val)) in rows.into_iter().enumerate() {
                    card = card.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .when(ridx > 0, |r| {
                                r.border_t_1().border_color(cx.theme().border.opacity(0.5))
                            })
                            .child(
                                div()
                                    .w(px(72.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(k),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(val),
                            ),
                    );
                }
                Some(card)
            } else {
                None
            };
            let mut body = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            let policy_badges = v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1p5()
                        .items_center()
                        .child(shell::badge(
                            if fail_fast {
                                "原子整体构建 · 失败全停"
                            } else {
                                "独立并行构建"
                            },
                            if fail_fast {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        ))
                        .when(wave_count > 0, |row| {
                            row.child(shell::badge(
                                if enforce_be_first {
                                    format!("后端优先 · 共 {wave_count} 波")
                                } else {
                                    format!("按依赖 · 共 {wave_count} 波")
                                },
                                shell::Tone::Success,
                                cx,
                            ))
                        })
                        .when(any_discard_dirty, |row| {
                            row.child(shell::badge(
                                "脏工作区将自动丢弃",
                                shell::Tone::Warning,
                                cx,
                            ))
                        }),
                )
                .when(any_discard_dirty, |col| {
                    col.child(shell::dialog_notice(
                        "triangle-alert",
                        "部分目标已设置为「丢弃未提交变更并继续」，执行前将运行 git reset --hard 与 git clean -fd（保留 .gitignore 依赖与 .env）。",
                        shell::Tone::Warning,
                        cx,
                    ))
                });
            for (idx, (label, src, isolated, will_pull)) in summary.iter().enumerate() {
                body = body.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(label.clone()),
                        )
                        .when(*will_pull, |r| {
                            r.child(shell::badge("构建前拉取远程", shell::Tone::Warning, cx))
                        })
                        .child(shell::badge(
                            src.clone(),
                            if *isolated {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                );
            }
            let confirm_btn = Button::new("cicd-confirm-go")
                .small()
                .when(is_prod_deploy, |b| b.danger())
                .when(!is_prod_deploy, |b| b.primary())
                .label(format!("开始{}", mode.label()))
                .on_click(move |_, w, cx| {
                    let reqs = reqs.clone();
                    let env = env.clone();
                    w.close_dialog(cx);
                    let _ = owner.update(cx, |v, cx| {
                        v.start_cicd_run(env, mode, reqs, w, cx);
                    });
                });
            dialog
                .title(title.clone())
                .description(desc)
                .width(px(660.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .when_some(target_card, |v, c| v.child(c))
                        .child(policy_badges)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-confirm-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(confirm_btn),
                )
        });
    }

    /// 在后台线程启动五段式本地 CI/CD 执行并通过 channel 流式刷新界面日志与阶段状态。
    fn start_cicd_run(
        &mut self,
        env: DeployEnv,
        mode: CicdRunMode,
        requests: Vec<CicdTargetRequest>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ops.as_ref().is_none_or(|o| o.cicd.running) {
            return;
        }
        if self.ui_state.cicd_dismissed_run_id.is_some() {
            self.ui_state.cicd_dismissed_run_id = None;
            self.persist_ui_state(cx);
        }
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        let key = ops.key;
        let (log_root, artifact_root, cache_root) = db.resolve_cicd_dirs(key, &ops.cicd.config);
        let ctx = CicdRunContext {
            lock_path: db.cicd_lock_dir(key),
            tmp_root: db.cicd_tmp_root(key),
            log_root,
            artifact_root,
            cache_root,
            keep_logs: ops.cicd.config.keep_logs,
            keep_runs: ops.cicd.config.keep_runs,
            manual_protected: ops.manual,
            cd_tools: CdToolOverrides::default(),
            toolchain: ops.cicd.config.toolchain.clone(),
            pull_before_primary_build: ops.cicd.config.pull_before_primary_build,
            fail_fast: ops.cicd.config.fail_fast,
            dirty_branch_policy: ops.cicd.config.dirty_branch_policy,
            enforce_backend_before_frontend: ops.cicd.config.enforce_backend_before_frontend,
        };
        let resources = ops.cicd.config.resources.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<CicdEvent>();
        ops.cicd.running = true;
        ops.cicd.cancelling = false;
        let run_env_name = env.name.clone();
        self.runtime
            .publish(crate::preview::runtime::DomainEvent::CicdStageUpdated {
                env_name: run_env_name,
                running: true,
                passed: None,
            });
        ops.cicd.war_room = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.live_logs.clear();
        ops.cicd.reset_log_tabs();
        ops.cicd.log_follow = true;
        ops.cicd.log_just_jumped = true;
        ops.cicd.log_scroll.scroll_to_bottom();
        ops.cicd.live_targets = requests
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
        cx.notify();

        let (done_tx, done_rx) = std::sync::mpsc::channel::<CicdRunRecord>();
        std::thread::spawn(move || {
            let record = execute_cicd_run_with_context(
                ctx,
                env,
                mode,
                resources,
                requests,
                cancel,
                &move |ev| {
                    let _ = tx.send(ev);
                },
            );
            let _ = done_tx.send(record);
        });

        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            let mut finished: Option<CicdRunRecord> = None;
            let mut poll_tick = 0u32;
            let mut last_tab_meta: Option<(String, RepoLogStage, String, u64)> = None;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                poll_tick = poll_tick.wrapping_add(1);
                let mut logs_batch = Vec::new();
                let mut targets_batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        CicdEvent::Log(l) => logs_batch.push(l),
                        CicdEvent::Target(t) => targets_batch.push(*t),
                    }
                }
                if finished.is_none()
                    && let Ok(rec) = done_rx.try_recv()
                {
                    finished = Some(rec);
                }
                let check_tab_log = poll_tick.is_multiple_of(3) || finished.is_some();
                let has_update = !logs_batch.is_empty()
                    || !targets_batch.is_empty()
                    || finished.is_some()
                    || check_tab_log;
                if has_update {
                    let fin = finished.clone();
                    let alive = cx
                        .update(|_window, cx| {
                            owner.update(cx, |v, cx| {
                                if let Some(ops) = &mut v.ops {
                                    let had_new_logs = !logs_batch.is_empty();
                                    let mut ui_changed =
                                        had_new_logs || !targets_batch.is_empty() || fin.is_some();
                                    if had_new_logs && ops.cicd.log_follow {
                                        if ops.cicd.log_just_jumped {
                                            ops.cicd.log_just_jumped = false;
                                        } else if !shell::is_scroll_near_bottom(
                                            &ops.cicd.log_scroll,
                                        ) {
                                            ops.cicd.log_follow = false;
                                        }
                                    }
                                    for l in logs_batch {
                                        if ops.cicd.live_logs.len() >= 1000 {
                                            let drop_n = ops.cicd.live_logs.len() - 999;
                                            ops.cicd.live_logs.drain(..drop_n);
                                        }
                                        ops.cicd.live_logs.push(l);
                                    }
                                    let had_target_updates = !targets_batch.is_empty();
                                    for t in targets_batch {
                                        if let Some(slot) =
                                            ops.cicd.live_targets.iter_mut().find(|x| x.id == t.id)
                                        {
                                            *slot = t;
                                        } else {
                                            ops.cicd.live_targets.push(t);
                                        }
                                    }
                                    if had_target_updates {
                                        ops.cicd.sync_open_log_repos();
                                    }
                                    let mut tab_log_updated = false;
                                    if check_tab_log
                                        && fin.is_none()
                                        && let Some((active_id, active_stage, path)) =
                                            ops.cicd.resolved_active_log_source()
                                    {
                                        let file_len =
                                            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                                        let changed = last_tab_meta.as_ref().is_none_or(
                                            |(lid, lstage, lp, ll)| {
                                                lid != &active_id
                                                    || *lstage != active_stage
                                                    || lp != &path
                                                    || *ll != file_len
                                            },
                                        );
                                        if changed {
                                            if ops.cicd.log_follow {
                                                if ops.cicd.log_just_jumped {
                                                    ops.cicd.log_just_jumped = false;
                                                } else if !shell::is_scroll_near_bottom(
                                                    &ops.cicd.log_scroll,
                                                ) {
                                                    ops.cicd.log_follow = false;
                                                }
                                            }
                                            if let Ok(lines) =
                                                read_log_tail_lines(Path::new(&path), 1500)
                                            {
                                                ops.cicd.tab_log_lines = lines;
                                                tab_log_updated = true;
                                                ui_changed = true;
                                            }
                                            last_tab_meta =
                                                Some((active_id, active_stage, path, file_len));
                                        }
                                    } else if ops.cicd.log_tab == LogViewTab::Summary {
                                        last_tab_meta = None;
                                    }
                                    if ((had_new_logs && ops.cicd.log_tab == LogViewTab::Summary)
                                        || tab_log_updated)
                                        && ops.cicd.log_follow
                                    {
                                        ops.cicd.log_scroll.scroll_to_bottom();
                                    }
                                    let save_pair = if let Some(rec) = fin {
                                        ops.cicd.running = false;
                                        ops.cicd.cancelling = false;
                                        ops.cicd.cancel = None;
                                        ops.cicd.live_targets = rec.targets.clone();
                                        ops.cicd.sync_open_log_repos();
                                        ops.cicd.live_logs = rec.log_tail.clone();
                                        ops.cicd.active_run = Some(rec.clone());
                                        ops.cicd.runs.insert(0, rec.clone());
                                        ops.cicd.runs.truncate(30);
                                        v.runtime.publish(
                                            crate::preview::runtime::DomainEvent::CicdStageUpdated {
                                                env_name: rec.env_name.clone(),
                                                running: false,
                                                passed: Some(rec.passed),
                                            },
                                        );
                                        if rec.passed {
                                            let msg = format!(
                                                "CI/CD {}通过（{} · {} 仓）",
                                                rec.mode.label(),
                                                rec.env_name,
                                                rec.targets.len()
                                            );
                                            v.error = None;
                                            v.receipt = Some(msg.clone());
                                            v.last_toasted_error = None;
                                            v.last_toasted_receipt = v.receipt.clone();
                                            cx.emit(WorkspaceEvent::Notify {
                                                level: spatial::NotifyLevel::Success,
                                                title: "CI/CD 执行通过".into(),
                                                message: msg,
                                                action: spatial::NotifyAction::OpenCicd,
                                            });
                                        } else if rec.cancelled {
                                            let msg = "CI/CD 执行已中止".to_owned();
                                            v.error = None;
                                            v.receipt = Some(msg.clone());
                                            v.last_toasted_error = None;
                                            v.last_toasted_receipt = v.receipt.clone();
                                            cx.emit(WorkspaceEvent::Notify {
                                                level: spatial::NotifyLevel::Warning,
                                                title: "CI/CD 已中止".into(),
                                                message: msg,
                                                action: spatial::NotifyAction::OpenCicd,
                                            });
                                        } else if let Some(failed) = rec
                                            .targets
                                            .iter()
                                            .find(|t| t.stage == TargetStage::Failed)
                                        {
                                            if let Some((stage, _)) = failed_log_stage_for(failed) {
                                                ops.cicd.open_repo_log_tab(&failed.id, Some(stage));
                                            }
                                            let reason = failed
                                                .error
                                                .as_deref()
                                                .unwrap_or("请查看右侧目标日志");
                                            let err_msg =
                                                format!("CI/CD 失败 · {}：{reason}", failed.label);
                                            v.receipt = None;
                                            v.error = Some(err_msg.clone());
                                            v.last_toasted_receipt = None;
                                            v.last_toasted_error = v.error.clone();
                                            cx.emit(WorkspaceEvent::Notify {
                                                level: spatial::NotifyLevel::Error,
                                                title: format!("CI/CD 失败 · {}", failed.label),
                                                message: err_msg,
                                                action: spatial::NotifyAction::OpenCicd,
                                            });
                                        } else {
                                            let err_msg =
                                                "CI/CD 执行失败，请查看右侧总日志诊断汇总"
                                                    .to_owned();
                                            v.receipt = None;
                                            v.error = Some(err_msg.clone());
                                            v.last_toasted_receipt = None;
                                            v.last_toasted_error = v.error.clone();
                                            cx.emit(WorkspaceEvent::Notify {
                                                level: spatial::NotifyLevel::Error,
                                                title: "CI/CD 执行失败".into(),
                                                message: err_msg,
                                                action: spatial::NotifyAction::OpenCicd,
                                            });
                                        }
                                        if ops.cicd.log_follow {
                                            ops.cicd.log_scroll.scroll_to_bottom();
                                        }
                                        Some((ops.key, rec))
                                    } else {
                                        None
                                    };
                                    if ui_changed {
                                        cx.notify();
                                    }
                                    save_pair
                                } else {
                                    None
                                }
                            })
                        })
                        .ok()
                        .and_then(Result::ok)
                        .flatten();
                    if let Some((key, rec)) = alive {
                        let _ = cx.update(|_, cx| {
                            let _ = owner.update(cx, |v, _| {
                                if let Ok(db) = v.workspace_db() {
                                    let _ = db.append_cicd_run(key, rec);
                                }
                            });
                        });
                    }
                    let _ = finished.is_some();
                }
                if finished.is_some() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 立即向所有在途 CI/CD 构建与传输进程组发送中止信号并给予即时界面反馈。
    pub(in crate::preview) fn abort_cicd_run(&mut self, cx: &mut Context<Self>) {
        let Some(ops) = &mut self.ops else { return };
        if !ops.cicd.running || ops.cicd.cancelling {
            return;
        }
        if let Some(flag) = &ops.cicd.cancel {
            flag.store(true, Ordering::SeqCst);
        }
        ops.cicd.cancelling = true;
        if ops.cicd.live_logs.len() >= 1000 {
            let drop_n = ops.cicd.live_logs.len() - 999;
            ops.cicd.live_logs.drain(..drop_n);
        }
        ops.cicd
            .live_logs
            .push("[GitSpace] 已发送中止指令，正在强制终止所有在途构建进程组…".to_owned());
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Warning,
            title: "正在中止 CI/CD".into(),
            message: "已发送中止指令，正在强制终止所有在途构建进程组…".into(),
            action: spatial::NotifyAction::OpenCicd,
        });
        cx.notify();
    }

    /// 清除面板上保留的上一次 CI/CD 执行结果态（持久化忽略当前记录 ID，历史记录完整保留）。
    pub(in crate::preview) fn clear_cicd_status(&mut self, cx: &mut Context<Self>) {
        let latest_id = {
            let Some(ops) = &mut self.ops else { return };
            if ops.cicd.running {
                return;
            }
            let id = ops
                .cicd
                .runs
                .first()
                .or(ops.cicd.active_run.as_ref())
                .map(|r| r.run_id.clone());
            ops.cicd.live_targets.clear();
            ops.cicd.live_logs.clear();
            ops.cicd.active_run = None;
            ops.cicd.reset_log_tabs();
            ops.cicd.log_maximized = false;
            ops.cicd.war_room = false;
            ops.cicd.summary_height = None;
            ops.cicd.cancelling = false;
            id
        };
        if let Some(id) = latest_id {
            self.ui_state.cicd_dismissed_run_id = Some(id);
            self.persist_ui_state(cx);
        }
        if self
            .error
            .as_deref()
            .is_some_and(|e| e.starts_with("CI/CD"))
        {
            self.error = None;
            self.last_toasted_error = None;
        }
        self.runtime.clear_cicd_status();
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: "已清除 CI/CD 状态".into(),
            message: "已清理当前面板状态，历史记录仍保留在「历史」抽屉中。".into(),
            action: spatial::NotifyAction::OpenCicd,
        });
        cx.notify();
    }

    /// 打开单仓 CI/CD 构建与产物配置弹窗。
    fn edit_cicd_target(&self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.targets.get(idx))
            .cloned()
        else {
            return;
        };
        let label_in = cx.new(|cx| InputState::new(w, cx).default_value(target.label.clone()));
        let pre_build_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.pre_build_cmd.join(" "))
                .placeholder(
                    "可选前置命令，如 pnpm run build:deps（留空自动识别 monorepo build:deps）",
                )
        });
        let build_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.build_cmd.join(" "))
                .placeholder("如 mvn -B clean package -Dmaven.test.skip=true")
        });
        let art_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.artifact_path.clone())
                .placeholder("相对工作树路径，支持末段 * 通配，如 target/*.jar")
        });
        let extra_label_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_label.clone().unwrap_or_default())
                .placeholder("留空表示无附属产物（如更新包）")
        });
        let extra_cmd_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_build_cmd.join(" "))
                .placeholder("附属产物构建命令")
        });
        let extra_art_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_artifact_path.clone())
                .placeholder("附属产物相对路径")
        });
        let key_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_target_key.clone())
                .placeholder("{target} 传参标识")
        });
        let dep_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_cmd_override.join(" "))
                .placeholder("留空继承环境默认发布脚本与参数")
        });
        let dev_br_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.dev_branch.clone().unwrap_or_default())
                .placeholder("默认开发分支（如 main / develop）")
        });
        let remote_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_name.clone())
                .placeholder("origin")
        });
        let reusable_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.reusable_deploy_dir.clone().unwrap_or_default())
                .placeholder("可选未纳管独立部署克隆目录（节省磁盘空间）")
        });
        let req_entry_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.verify_required_entry.clone().unwrap_or_default())
                .placeholder("如 index.html")
        });
        let entry_pat_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.verify_entry_pattern.clone().unwrap_or_default())
                .placeholder("如 /app/ 资源前缀")
        });
        let rdest_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_dest_path.clone().unwrap_or_default())
                .placeholder("支持 {remote_app_dir} / {target} / {env} / {artifact_name}")
        });
        let rscript_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_script_override.clone().unwrap_or_default())
                .placeholder("留空继承环境默认远端部署脚本")
        });
        let rargs_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_script_args_override.join(" "))
                .placeholder("留空继承环境默认远端参数模板")
        });
        let rhealth_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.post_deploy_health_url.clone().unwrap_or_default())
                .placeholder("留空继承环境健康检查 URL")
        });
        let deploy_order_in =
            cx.new(|cx| InputState::new(w, cx).default_value(target.deploy_order.to_string()));
        let deploy_deps_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_depends_on.join(", "))
                .placeholder("前置发布目标 ID，逗号分隔（如 backend-api）")
        });
        let build_deps_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.build_depends_on.join(", "))
                .placeholder("前置构建目标 ID，逗号分隔（留空可并行构建）")
        });
        let stage_state = std::rc::Rc::new(std::cell::Cell::new(target.deploy_stage));
        let verify_state = std::rc::Rc::new(std::cell::Cell::new(target.verify_archive));
        let req_pri_state = std::rc::Rc::new(std::cell::Cell::new(target.extra_requires_primary));
        let zip_state = std::rc::Rc::new(std::cell::Cell::new(target.package_as_zip));
        let nosym_state = std::rc::Rc::new(std::cell::Cell::new(target.forbid_symlinks));
        let cache_state = std::rc::Rc::new(std::cell::Cell::new(target.use_build_cache));
        let pull_state = std::rc::Rc::new(std::cell::Cell::new(target.pull_before_primary_build));
        let dirty_state = std::rc::Rc::new(std::cell::Cell::new(target.dirty_branch_policy));
        let owner = cx.weak_entity();
        let repo_rel = target.repo_rel.clone();
        let repo_label = match self.workspace_root_path() {
            Some(root) => crate::preview::format_repo_key_display(root, &repo_rel),
            None => repo_rel.clone(),
        };
        let repo_root_for_pick = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.choices.get(&target.repo_rel))
            .map(|c| c.repo_root.clone());
        let inherited_summary = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.current_env_preview())
            .map(|pv| {
                let s = &pv.server;
                format!(
                    "当前环境继承：{}@{}:{} · 上传 {} · 脚本 {}",
                    s.user.trim(),
                    s.host.trim(),
                    s.port,
                    s.remote_upload_dir,
                    if s.remote_script.trim().is_empty() {
                        "(未配置)"
                    } else {
                        s.remote_script.trim()
                    }
                )
            })
            .unwrap_or_else(|| "当前环境尚未配置原生 SSH/SCP 服务器信息".into());
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, verify_s, req_s, zip_s, nosym_s, cache_s, pull_s, dirty_s, stage_s) = (
                owner.clone(),
                verify_state.clone(),
                req_pri_state.clone(),
                zip_state.clone(),
                nosym_state.clone(),
                cache_state.clone(),
                pull_state.clone(),
                dirty_state.clone(),
                stage_state.clone(),
            );
            let (do_i, dd_i, bd_i) = (
                deploy_order_in.clone(),
                deploy_deps_in.clone(),
                build_deps_in.clone(),
            );
            let (l, pb, b, a, el, ec, ea, k, d) = (
                label_in.clone(),
                pre_build_in.clone(),
                build_in.clone(),
                art_in.clone(),
                extra_label_in.clone(),
                extra_cmd_in.clone(),
                extra_art_in.clone(),
                key_in.clone(),
                dep_in.clone(),
            );
            let (db_i, rm_i, rd_i, re_i, ep_i, rds_i, rsc_i, ra_i, rh_i) = (
                dev_br_in.clone(),
                remote_in.clone(),
                reusable_dir_in.clone(),
                req_entry_in.clone(),
                entry_pat_in.clone(),
                rdest_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                rhealth_in.clone(),
            );
            let field = |name: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(name),
                    )
                    .child(Input::new(input).small())
            };
            let v_chk = verify_s.clone();
            let r_chk = req_s.clone();
            let z_chk = zip_s.clone();
            let ns_chk = nosym_s.clone();
            let ca_chk = cache_s.clone();
            let (owner_pick1, owner_pick2, owner_pick3) =
                (owner.clone(), owner.clone(), owner.clone());
            let (art_pick, ex_art_pick, rdir_pick) =
                (art_in.clone(), extra_art_in.clone(), reusable_dir_in.clone());
            let (rr1, rr2) = (repo_root_for_pick.clone(), repo_root_for_pick.clone());
            let inh_line = inherited_summary.clone();
            let pull_cur = pull_s.get();
            let (pull_c1, pull_c2, pull_c3) = (pull_s.clone(), pull_s.clone(), pull_s.clone());
            let (o_pull1, o_pull2, o_pull3) = (owner.clone(), owner.clone(), owner.clone());
            let dirty_cur = dirty_s.get();
            let (dc0, dc1, dc2, dc3) = (
                dirty_s.clone(),
                dirty_s.clone(),
                dirty_s.clone(),
                dirty_s.clone(),
            );
            let (od0, od1, od2, od3) = (owner.clone(), owner.clone(), owner.clone(), owner.clone());
            let body = v_flex()
                .id("cicd-target-form")
                .w_full()
                .max_h(px(460.))
                .overflow_y_scroll()
                .pr_2()
                .gap_2p5()
                .child(field("显示名称", &label_in))
                .child(field(
                    "前置构建命令（可选，如 pnpm run build:deps）",
                    &pre_build_in,
                ))
                .child(field("主构建命令（空格分隔参数，不经 shell）", &build_in))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(div().flex_1().child(field("主产物相对路径（支持末段 * 通配）", &art_in)))
                        .child(
                            Button::new("cicd-t-pick-art")
                                .small()
                                .outline()
                                .label("选取…")
                                .on_click(move |_, w, cx| {
                                    let inp = art_pick.clone();
                                    let base = rr1.clone();
                                    let _ = owner_pick1.update(cx, |v, cx| {
                                        v.pick_path_into_input(
                                            inp,
                                            true,
                                            true,
                                            "选择主构建产物文件或目录",
                                            base,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            Checkbox::new("cicd-t-verify")
                                .label("校验归档头 / 目录非空")
                                .checked(verify_s.get())
                                .on_click(move |checked, _, _| v_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-zip")
                                .label("目录自动打 ZIP")
                                .checked(zip_s.get())
                                .on_click(move |checked, _, _| z_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-nosym")
                                .label("禁止符号链接")
                                .checked(nosym_s.get())
                                .on_click(move |checked, _, _| ns_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-cache")
                                .label("内容指纹缓存")
                                .checked(cache_s.get())
                                .on_click(move |checked, _, _| ca_chk.set(*checked)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().flex_1().child(field("必需入口文件（可选）", &req_entry_in)))
                        .child(div().flex_1().child(field("入口特征文本（可选）", &entry_pat_in))),
                )
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("发布分支与独立部署目录"),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().flex_1().child(field("默认开发分支", &dev_br_in)))
                        .child(div().w(px(120.)).child(field("远端名", &remote_in))),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("主检出构建前拉取远程"),
                        )
                        .child(
                            shell::segmented_wrap(cx)
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-pull-inherit",
                                        pull_cur.is_none(),
                                        cx,
                                    )
                                    .child("继承工作区默认")
                                    .on_click(move |_, _, cx| {
                                        pull_c1.set(None);
                                        let _ = o_pull1.update(cx, |_, cx| cx.notify());
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-pull-on",
                                        pull_cur == Some(true),
                                        cx,
                                    )
                                    .child("始终拉取")
                                    .on_click(move |_, _, cx| {
                                        pull_c2.set(Some(true));
                                        let _ = o_pull2.update(cx, |_, cx| cx.notify());
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-pull-off",
                                        pull_cur == Some(false),
                                        cx,
                                    )
                                    .child("不拉取")
                                    .on_click(move |_, _, cx| {
                                        pull_c3.set(Some(false));
                                        let _ = o_pull3.update(cx, |_, cx| cx.notify());
                                    }),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("未提交变更处理（单仓覆写）"),
                        )
                        .child(
                            shell::segmented_wrap(cx)
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-inherit",
                                        dirty_cur.is_none(),
                                        cx,
                                    )
                                    .child("继承工作区默认")
                                    .on_click(move |_, w, cx| {
                                        dc0.set(None);
                                        let _ = od0.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-fail",
                                        dirty_cur == Some(DirtyBranchPolicy::Fail),
                                        cx,
                                    )
                                    .child("直接失败")
                                    .on_click(move |_, w, cx| {
                                        dc1.set(Some(DirtyBranchPolicy::Fail));
                                        let _ = od1.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-discard",
                                        dirty_cur == Some(DirtyBranchPolicy::DiscardAndContinue),
                                        cx,
                                    )
                                    .child("丢弃继续")
                                    .on_click(move |_, w, cx| {
                                        dc2.set(Some(DirtyBranchPolicy::DiscardAndContinue));
                                        let _ = od2.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-keep",
                                        dirty_cur == Some(DirtyBranchPolicy::KeepAndBuild),
                                        cx,
                                    )
                                    .child("保留构建")
                                    .on_click(move |_, w, cx| {
                                        dc3.set(Some(DirtyBranchPolicy::KeepAndBuild));
                                        let _ = od3.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(
                            div()
                                .flex_1()
                                .child(field("独立部署克隆目录（可选，节省工作树空间）", &reusable_dir_in)),
                        )
                        .child(
                            Button::new("cicd-t-pick-rdir")
                                .small()
                                .outline()
                                .label("选取…")
                                .on_click(move |_, w, cx| {
                                    let inp = rdir_pick.clone();
                                    let _ = owner_pick2.update(cx, |v, cx| {
                                        v.pick_path_into_input(
                                            inp,
                                            false,
                                            true,
                                            "选择独立部署克隆目录",
                                            None,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("远端 CD 覆写（留空继承环境配置）"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(inh_line),
                )
                .child(field("发布目标标识 {target}", &key_in))
                .child(field("服务器最终原子落盘路径（可选）", &rdest_in))
                .child(field("单仓远端部署脚本覆写（可选）", &rscript_in))
                .child(field("单仓远端参数模板覆写（可选）", &rargs_in))
                .child(field("单仓健康检查 URL 覆写（可选）", &rhealth_in))
                .child(field("单仓本地发布命令覆写（可选）", &dep_in))
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("流水线编排与依赖"),
                )
                .child({
                    let cur_stage = stage_s.get();
                    v_flex().gap_1().child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("发布阶段角色"),
                    ).child(
                        shell::segmented_wrap(cx).children(DeployStage::ALL.into_iter().map(
                            |st| {
                                let sc = stage_s.clone();
                                let o_st = owner.clone();
                                shell::segmented_item(
                                    SharedString::from(format!("cicd-t-stage-{}", st.rank())),
                                    cur_stage == st,
                                    cx,
                                )
                                .child(st.short_label())
                                .on_click(move |_, w, cx| {
                                    sc.set(st);
                                    let _ = o_st.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                })
                            },
                        )),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().w(px(140.)).child(field("同阶段顺序（越小越先）", &deploy_order_in)))
                        .child(div().flex_1().child(field("发布前置依赖 ID（逗号分隔）", &deploy_deps_in))),
                )
                .child(field("构建前置依赖 ID（逗号分隔，留空并行）", &build_deps_in))
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("附属产物（可选）"),
                )
                .child(field("附属产物名称（可选，留空禁用）", &extra_label_in))
                .child(field("附属构建命令（可选）", &extra_cmd_in))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(
                            div()
                                .flex_1()
                                .child(field("附属产物相对路径（可选）", &extra_art_in)),
                        )
                        .child(
                            Button::new("cicd-t-pick-eart")
                                .small()
                                .outline()
                                .label("选取…")
                                .on_click(move |_, w, cx| {
                                    let inp = ex_art_pick.clone();
                                    let base = rr2.clone();
                                    let _ = owner_pick3.update(cx, |v, cx| {
                                        v.pick_path_into_input(
                                            inp,
                                            true,
                                            true,
                                            "选择附属产物文件或目录",
                                            base,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(
                    Checkbox::new("cicd-t-req-pri")
                        .label("勾选附属时联动勾选主产物")
                        .checked(req_s.get())
                        .on_click(move |checked, _, _| r_chk.set(*checked)),
                );
            dialog
                .title(format!("单仓 CI/CD 配置 · {repo_label}"))
                .description("支持占位符 {env} {target} {artifact} {remote_artifact} {remote_staged} {extra_artifact} {worktree} {branch} {commit} {dry_run_flag}。")
                .width(px(640.))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-t-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-t-save")
                                .small()
                                .primary()
                                .label("保存配置")
                                .on_click(move |_, w, cx| {
                                    let (lb, pre_bd, bd, ar, exl, exc, exa, ky, dp) = (
                                        l.read(cx).value().trim().to_owned(),
                                        split_argv(&pb.read(cx).value()),
                                        split_argv(&b.read(cx).value()),
                                        a.read(cx).value().trim().to_owned(),
                                        el.read(cx).value().trim().to_owned(),
                                        split_argv(&ec.read(cx).value()),
                                        ea.read(cx).value().trim().to_owned(),
                                        k.read(cx).value().trim().to_owned(),
                                        split_argv(&d.read(cx).value()),
                                    );
                                    let (dev_br, rname, rdir, req_e, epat, rdest, rsc, rargs, rh) = (
                                        db_i.read(cx).value().trim().to_owned(),
                                        rm_i.read(cx).value().trim().to_owned(),
                                        rd_i.read(cx).value().trim().to_owned(),
                                        re_i.read(cx).value().trim().to_owned(),
                                        ep_i.read(cx).value().trim().to_owned(),
                                        rds_i.read(cx).value().trim().to_owned(),
                                        rsc_i.read(cx).value().trim().to_owned(),
                                        split_argv(&ra_i.read(cx).value()),
                                        rh_i.read(cx).value().trim().to_owned(),
                                    );
                                    let ver = verify_s.get();
                                    let rp = req_s.get();
                                    let pk_zip = zip_s.get();
                                    let nosym = nosym_s.get();
                                    let ucache = cache_s.get();
                                    let pull_override = pull_s.get();
                                    let dirty_override = dirty_s.get();
                                    let stage_val = stage_s.get();
                                    let order_val = do_i
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<i32>()
                                        .unwrap_or(0);
                                    let deploy_deps: Vec<String> = dd_i
                                        .read(cx)
                                        .value()
                                        .split([',', '，', ' '])
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    let build_deps: Vec<String> = bd_i
                                        .read(cx)
                                        .value()
                                        .split([',', '，', ' '])
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(t) = ops.cicd.config.targets.get_mut(idx)
                                        {
                                            if !lb.is_empty() {
                                                t.label = lb;
                                            }
                                            t.pre_build_cmd = pre_bd;
                                            t.build_cmd = bd;
                                            t.artifact_path = ar;
                                            t.extra_label = (!exl.is_empty()).then_some(exl);
                                            t.extra_build_cmd = exc;
                                            t.extra_artifact_path = exa;
                                            t.deploy_target_key = ky;
                                            t.deploy_cmd_override = dp;
                                            t.verify_archive = ver;
                                            t.extra_requires_primary = rp;
                                            t.package_as_zip = pk_zip;
                                            t.forbid_symlinks = nosym;
                                            t.use_build_cache = ucache;
                                            t.pull_before_primary_build = pull_override;
                                            t.dirty_branch_policy = dirty_override;
                                            t.deploy_stage = stage_val;
                                            t.deploy_order = order_val;
                                            t.deploy_depends_on = deploy_deps;
                                            t.build_depends_on = build_deps;
                                            t.dev_branch = (!dev_br.is_empty()).then_some(dev_br);
                                            t.remote_name = if rname.is_empty() {
                                                "origin".into()
                                            } else {
                                                rname
                                            };
                                            t.reusable_deploy_dir =
                                                (!rdir.is_empty()).then_some(rdir);
                                            t.verify_required_entry =
                                                (!req_e.is_empty()).then_some(req_e);
                                            t.verify_entry_pattern =
                                                (!epat.is_empty()).then_some(epat);
                                            t.remote_dest_path =
                                                (!rdest.is_empty()).then_some(rdest);
                                            t.remote_script_override =
                                                (!rsc.is_empty()).then_some(rsc);
                                            t.remote_script_args_override = rargs;
                                            t.post_deploy_health_url =
                                                (!rh.is_empty()).then_some(rh);
                                        }
                                        v.persist_cicd_config("已保存单仓 CI/CD 配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开环境配置弹窗（支持修改发布脚本、外部 `.conf` 0600 同步以及服务器 SSH/CD 配置）。
    pub(in crate::preview) fn edit_cicd_env(&self, w: &mut Window, cx: &mut Context<Self>) {
        let idx = self.ops.as_ref().map(|o| o.cicd.active_env).unwrap_or(0);
        self.edit_cicd_env_at(idx, w, cx);
    }

    /// 打开指定索引环境的配置弹窗。
    pub(in crate::preview) fn edit_cicd_env_at(
        &self,
        idx: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(env) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.environments.get(idx).cloned())
        else {
            return;
        };
        let preview_opt = resolve_env_server_preview(&env);
        let srv = preview_opt
            .as_ref()
            .map(|p| p.server.clone())
            .or_else(|| env.server.clone())
            .unwrap_or_default();
        let initial_status = match &preview_opt {
            Some(pv) if pv.from_conf_fallback => format!(
                "已从 .conf 自动预填非密信息（{} · {} · {}）。点「保存环境」即可启用原生 SSH/SCP CD，密码留空保留原密码。",
                if pv.conf_is_0600 { "权限 0600" } else { "权限非 0600" },
                if pv.has_ssh_password { "SSH 密码已配" } else { "SSH 密码未配" },
                if pv.has_sudo_password { "sudo 密码已配" } else { "sudo 密码未配" }
            ),
            Some(pv) if pv.conf_exists => format!(
                "当前已绑定原生 SSH/SCP（{} · {} · {}）。",
                if pv.conf_is_0600 { "权限 0600" } else { "权限非 0600" },
                if pv.has_ssh_password { "SSH 密码已配" } else { "SSH 密码未配" },
                if pv.has_sudo_password { "sudo 密码已配" } else { "sudo 密码未配" }
            ),
            _ => "未填写服务器 Host 时将使用下方本地发布脚本；可选择外部 0600 .conf 后点「从 .conf 载入」。".into(),
        };
        let status_msg = std::rc::Rc::new(std::cell::RefCell::new(initial_status));
        let prefix_default = normalize_conf_prefix(&srv.conf_prefix, &env.id);

        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(env.name.clone()));
        let cfg_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.config_path.clone().unwrap_or_default())
                .placeholder("外部 0600 .conf 绝对路径（保存时同步非密与新密码）")
        });
        let prefix_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(prefix_default)
                .placeholder("如 TEST 或 PROD")
        });
        let script_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.deploy_script.clone().unwrap_or_default())
                .placeholder("可选本地发布脚本路径（未配置服务器 SSH 时使用）")
        });
        let args_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.deploy_args.join(" "))
                .placeholder("{env} {target} {artifact} {dry_run_flag}")
        });

        let host_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.host.clone())
                .placeholder("留空则不启用原生 SSH/SCP 发布")
        });
        let port_in = cx.new(|cx| InputState::new(w, cx).default_value(srv.port.to_string()));
        let user_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.user.clone())
                .placeholder("如 deploy")
        });
        let key_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.ssh_key_path.clone().unwrap_or_default())
                .placeholder("留空沿用系统默认私钥或 SSH Agent")
        });
        let ssh_pw_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("留空保持外部 0600 文件原密码（不写入 json）")
        });
        let sudo_pw_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("留空保持外部 0600 文件原密码（不写入 json）")
        });
        let upload_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_upload_dir.clone())
                .placeholder("/tmp")
        });
        let app_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_app_dir.clone())
                .placeholder("如 /opt/app")
        });
        let rscript_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_script.clone())
                .placeholder("如 /opt/app/deploy.sh")
        });
        let rargs_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_script_args.join(" "))
                .placeholder("如 deploy {target} {remote_artifact}")
        });
        let health_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.health_check_url.clone().unwrap_or_default())
                .placeholder("可选 http(s)://... 健康探针")
        });

        let is_prod = std::rc::Rc::new(std::cell::Cell::new(env.production));
        let req_600 = std::rc::Rc::new(std::cell::Cell::new(env.require_0600));
        let use_pw = std::rc::Rc::new(std::cell::Cell::new(srv.auth_mode == SshAuthMode::Password));
        let use_sudo = std::rc::Rc::new(std::cell::Cell::new(srv.use_sudo));
        let keep_uploaded = std::rc::Rc::new(std::cell::Cell::new(srv.keep_uploaded_artifact));
        let existing_ops = srv.remote_ops.clone();
        let existing_preflight = srv.preflight_cmd.clone();
        let existing_timeout = srv.health_timeout_secs;
        let env_id_str = env.id.clone();

        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, prod_s, mode_s, pw_mode_s, sudo_s, keep_s, st_rc) = (
                owner.clone(),
                is_prod.clone(),
                req_600.clone(),
                use_pw.clone(),
                use_sudo.clone(),
                keep_uploaded.clone(),
                status_msg.clone(),
            );
            let (o_sw1, o_sw2, o_sw3, o_sw4, o_sw5) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let (o_pk_conf, o_pk_key, o_pk_ls, o_view_ls) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let (pk_conf_in, pk_key_in, pk_ls_in, view_ls_in) = (
                cfg_in.clone(),
                key_in.clone(),
                script_in.clone(),
                script_in.clone(),
            );
            let st_load = st_rc.clone();
            let (n, c, pf, s, a) = (
                name_in.clone(),
                cfg_in.clone(),
                prefix_in.clone(),
                script_in.clone(),
                args_in.clone(),
            );
            let (hi, pi, ui, ki, spw, sdpw, udi, adi, rsi, rai, hli) = (
                host_in.clone(),
                port_in.clone(),
                user_in.clone(),
                key_in.clone(),
                ssh_pw_in.clone(),
                sudo_pw_in.clone(),
                upload_dir_in.clone(),
                app_dir_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                health_in.clone(),
            );
            let p_c = prod_s.clone();
            let m_c = mode_s.clone();
            let pm_c = pw_mode_s.clone();
            let sd_c = sudo_s.clone();
            let kp_c = keep_s.clone();

            let load_owner = owner.clone();
            let test_owner = owner.clone();
            let (t_hi, t_pi, t_ui, t_ki, t_cfg, t_pfx, t_udi, t_adi, t_rsi, t_rai, t_hli) = (
                host_in.clone(),
                port_in.clone(),
                user_in.clone(),
                key_in.clone(),
                cfg_in.clone(),
                prefix_in.clone(),
                upload_dir_in.clone(),
                app_dir_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                health_in.clone(),
            );
            let (t_spw, t_sdpw, t_pm, t_sd, t_kp, t_r600) = (
                ssh_pw_in.clone(),
                sudo_pw_in.clone(),
                pw_mode_s.clone(),
                sudo_s.clone(),
                keep_s.clone(),
                mode_s.clone(),
            );
            let st_test = st_rc.clone();
            let env_id_for_test = env_id_str.clone();
            let ops_for_test = existing_ops.clone();
            let preflight_for_test = existing_preflight.clone();
            let (lc, lpf, lhi, lpi, lui, lki, ludi, ladi, lrsi, lrai, lhli) = (
                cfg_in.clone(),
                prefix_in.clone(),
                host_in.clone(),
                port_in.clone(),
                user_in.clone(),
                key_in.clone(),
                upload_dir_in.clone(),
                app_dir_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                health_in.clone(),
            );
            let (l_pm, l_sd, l_kp) = (pw_mode_s.clone(), sudo_s.clone(), keep_s.clone());
            let env_id_for_load = env_id_str.clone();
            let env_id_for_save = env_id_str.clone();
            let ops_for_save = existing_ops.clone();
            let preflight_for_save = existing_preflight.clone();

            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(Input::new(input).small())
            };
            let cur_status_text = st_rc.borrow().clone();
            let t_dlg = cx.theme();
            let card_bg = t_dlg.muted.opacity(0.22);
            let card_border = t_dlg.border.opacity(0.75);
            let card_hdr = |icon_name: &'static str, title: &'static str, sub: &'static str| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .pb_1p5()
                    .border_b_1()
                    .border_color(card_border)
                    .child(shell::icon(icon_name).size(px(13.)).text_color(t_dlg.primary))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t_dlg.muted_foreground)
                            .child(sub),
                    )
            };
            dialog
                .title(format!("环境与服务器 CD 配置 · {}", env.id))
                .description("密码仅同步至外部 0600 .conf，绝不写入 cicd-config.json 或回填到界面。")
                .width(px(720.))
                .child(
                    v_flex()
                        .id("cicd-env-form")
                        .w_full()
                        .max_h(px(540.))
                        .overflow_y_scroll()
                        .pr_2()
                        .pb_3()
                        .gap_3()
                        .child(
                            div()
                                .w_full()
                                .px_3()
                                .py_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(card_border)
                                .bg(t_dlg.muted.opacity(0.42))
                                .text_xs()
                                .text_color(t_dlg.foreground)
                                .whitespace_normal()
                                .child(cur_status_text),
                        )
                        // 卡片 1：环境与权限
                        .child(
                            v_flex()
                                .w_full()
                                .p_3()
                                .gap_2p5()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .child(card_hdr("shield-check", "环境与权限", "标识与外部凭据文件"))
                                .child(field("环境名称", &name_in))
                                .child(
                                    h_flex()
                                        .gap_5()
                                        .items_center()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-prod")
                                                        .checked(prod_s.get())
                                                        .on_click(move |checked, _, cx| {
                                                            p_c.set(*checked);
                                                            let _ = o_sw1
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("正式环境（强警告）")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-600")
                                                        .checked(req_s_val(&mode_s))
                                                        .on_click(move |checked, _, cx| {
                                                            m_c.set(*checked);
                                                            let _ = o_sw2
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("校验 0600 权限")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_end()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("外部 .conf 文件路径", &cfg_in)),
                                        )
                                        .child(
                                            Button::new("cicd-env-pick-conf")
                                                .small()
                                                .outline()
                                                .label("选取…")
                                                .on_click(move |_, w, cx| {
                                                    let inp = pk_conf_in.clone();
                                                    let _ = o_pk_conf.update(cx, |v, cx| {
                                                        v.pick_path_into_input(
                                                            inp,
                                                            true,
                                                            false,
                                                            "选择外部 .conf 配置文件",
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .child(div().w(px(90.)).child(field("变量前缀", &prefix_in)))
                                        .child(
                                            Button::new("cicd-env-load-conf")
                                                .small()
                                                .outline()
                                                .label("从 .conf 载入")
                                                .on_click(move |_, w, cx| {
                                                    let path_s =
                                                        lc.read(cx).value().trim().to_owned();
                                                    let pfx = normalize_conf_prefix(
                                                        lpf.read(cx).value().trim(),
                                                        &env_id_for_load,
                                                    );
                                                    match load_env_from_conf(
                                                        Path::new(&path_s),
                                                        &pfx,
                                                        false,
                                                    ) {
                                                        Ok((loaded, creds)) => {
                                                            lhi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.host.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lpi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.port.to_string(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lui.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.user.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lki.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .ssh_key_path
                                                                        .clone()
                                                                        .unwrap_or_default(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            ludi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .remote_upload_dir
                                                                        .clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            ladi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.remote_app_dir.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lrsi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.remote_script.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lrai.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .remote_script_args
                                                                        .join(" "),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lhli.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .health_check_url
                                                                        .clone()
                                                                        .unwrap_or_default(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            l_pm.set(
                                                                loaded.auth_mode
                                                                    == SshAuthMode::Password,
                                                            );
                                                            l_sd.set(loaded.use_sudo);
                                                            l_kp.set(loaded.keep_uploaded_artifact);
                                                            *st_load.borrow_mut() = format!(
                                                                "已载入 {}@{}:{}（{} · {}），密码未回填，留空可保留原密码。",
                                                                loaded.user,
                                                                loaded.host,
                                                                loaded.port,
                                                                if creds.ssh_password.is_some() {
                                                                    "SSH 密码已配"
                                                                } else {
                                                                    "SSH 密码未配"
                                                                },
                                                                if creds.sudo_password.is_some() {
                                                                    "sudo 密码已配"
                                                                } else {
                                                                    "sudo 密码未配"
                                                                }
                                                            );
                                                            let _ = load_owner.update(cx, |v, cx| {
                                                                v.error = None;
                                                                cx.notify();
                                                            });
                                                        }
                                                        Err(e) => {
                                                            *st_load.borrow_mut() =
                                                                format!("读取 .conf 失败 · {e}");
                                                            let _ = load_owner.update(cx, |v, cx| {
                                                                v.error = Some(format!(
                                                                    "读取 .conf 失败 · {e}"
                                                                ));
                                                                cx.notify();
                                                            });
                                                        }
                                                    }
                                                }),
                                        ),
                                ),
                        )
                        // 卡片 2：SSH 连接与认证
                        .child(
                            v_flex()
                                .w_full()
                                .p_3()
                                .gap_2p5()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .child(card_hdr(
                                    "server",
                                    "SSH 连接与认证",
                                    "填写 Host 启用原生并发上传与部署",
                                ))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("服务器 Host / IP", &host_in)),
                                        )
                                        .child(div().w(px(90.)).child(field("端口", &port_in)))
                                        .child(div().w(px(140.)).child(field("用户名", &user_in))),
                                )
                                .child(
                                    h_flex()
                                        .gap_4()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            shell::segmented_wrap(cx)
                                                .child(
                                                    shell::segmented_item(
                                                        "cicd-env-auth-key",
                                                        !req_s_val(&pw_mode_s),
                                                        cx,
                                                    )
                                                    .child("SSH 密钥")
                                                    .on_click({
                                                        let pm = pm_c.clone();
                                                        let o = o_sw3.clone();
                                                        move |_, _, cx| {
                                                            pm.set(false);
                                                            let _ = o.update(cx, |_, cx| {
                                                                cx.notify()
                                                            });
                                                        }
                                                    }),
                                                )
                                                .child(
                                                    shell::segmented_item(
                                                        "cicd-env-auth-pw",
                                                        req_s_val(&pw_mode_s),
                                                        cx,
                                                    )
                                                    .child("SSH 密码")
                                                    .on_click(move |_, _, cx| {
                                                        pm_c.set(true);
                                                        let _ =
                                                            o_sw3.update(cx, |_, cx| cx.notify());
                                                    }),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-sudo")
                                                        .checked(req_s_val(&sudo_s))
                                                        .on_click(move |checked, _, cx| {
                                                            sd_c.set(*checked);
                                                            let _ = o_sw4
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("远端使用 sudo")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-keep-up")
                                                        .checked(req_s_val(&keep_s))
                                                        .on_click(move |checked, _, cx| {
                                                            kp_c.set(*checked);
                                                            let _ = o_sw5
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("成功后保留暂存")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_end()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("SSH 私钥路径（密钥模式可选）", &key_in)),
                                        )
                                        .child(
                                            Button::new("cicd-env-pick-key")
                                                .small()
                                                .outline()
                                                .label("选取…")
                                                .on_click(move |_, w, cx| {
                                                    let inp = pk_key_in.clone();
                                                    let _ = o_pk_key.update(cx, |v, cx| {
                                                        v.pick_path_into_input(
                                                            inp,
                                                            true,
                                                            false,
                                                            "选择 SSH 私钥文件",
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("SSH 密码（仅同步至 .conf）", &ssh_pw_in)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("sudo 密码（仅同步至 .conf）", &sudo_pw_in)),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .justify_end()
                                        .child(
                                            Button::new("cicd-env-test-conn")
                                                .xsmall()
                                                .outline()
                                                .icon(shell::icon("activity").size(px(12.)))
                                                .label("测试连接")
                                                .on_click(move |_, _, cx| {
                                                    let host =
                                                        t_hi.read(cx).value().trim().to_owned();
                                                    let port = t_pi
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .parse::<u16>()
                                                        .ok()
                                                        .filter(|&v| v > 0)
                                                        .unwrap_or(22);
                                                    let user =
                                                        t_ui.read(cx).value().trim().to_owned();
                                                    let kp =
                                                        t_ki.read(cx).value().trim().to_owned();
                                                    let cfg_p =
                                                        t_cfg.read(cx).value().trim().to_owned();
                                                    let pfx = normalize_conf_prefix(
                                                        t_pfx.read(cx).value().trim(),
                                                        &env_id_for_test,
                                                    );
                                                    let srv_cfg = ServerSshConfig {
                                                        host,
                                                        port,
                                                        user,
                                                        auth_mode: if t_pm.get() {
                                                            SshAuthMode::Password
                                                        } else {
                                                            SshAuthMode::Key
                                                        },
                                                        ssh_key_path: (!kp.is_empty()).then_some(kp),
                                                        use_sudo: t_sd.get(),
                                                        conf_prefix: pfx.clone(),
                                                        remote_app_dir: t_adi
                                                            .read(cx)
                                                            .value()
                                                            .trim()
                                                            .to_owned(),
                                                        remote_upload_dir: {
                                                            let u = t_udi
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_owned();
                                                            if u.is_empty() {
                                                                "/tmp".into()
                                                            } else {
                                                                u
                                                            }
                                                        },
                                                        keep_uploaded_artifact: t_kp.get(),
                                                        remote_script: t_rsi
                                                            .read(cx)
                                                            .value()
                                                            .trim()
                                                            .to_owned(),
                                                        remote_script_args: split_argv(
                                                            &t_rai.read(cx).value(),
                                                        ),
                                                        preflight_cmd: preflight_for_test.clone(),
                                                        health_check_url: {
                                                            let u = t_hli
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_owned();
                                                            (!u.is_empty()).then_some(u)
                                                        },
                                                        health_timeout_secs: existing_timeout,
                                                        remote_ops: ops_for_test.clone(),
                                                    };
                                                    if let Err(e) =
                                                        validate_server_ssh_config(&srv_cfg)
                                                    {
                                                        *st_test.borrow_mut() =
                                                            format!("配置校验未通过 · {e}");
                                                        let _ = test_owner
                                                            .update(cx, |_, cx| cx.notify());
                                                        return;
                                                    }
                                                    let mut creds = EnvServerCredentials::default();
                                                    if !cfg_p.is_empty()
                                                        && let Ok((_, loaded)) = load_env_from_conf(
                                                            Path::new(&cfg_p),
                                                            &pfx,
                                                            t_r600.get(),
                                                        )
                                                    {
                                                        creds = loaded;
                                                    }
                                                    let typed_ssh =
                                                        t_spw.read(cx).value().to_string();
                                                    let typed_sudo =
                                                        t_sdpw.read(cx).value().to_string();
                                                    if !typed_ssh.is_empty() {
                                                        creds.ssh_password = Some(typed_ssh);
                                                    }
                                                    if !typed_sudo.is_empty() {
                                                        creds.sudo_password = Some(typed_sudo);
                                                    }
                                                    *st_test.borrow_mut() = format!(
                                                        "正在探测 {}@{}:{} …",
                                                        srv_cfg.user, srv_cfg.host, srv_cfg.port
                                                    );
                                                    let _ = test_owner
                                                        .update(cx, |_, cx| cx.notify());
                                                    let (tx, rx) =
                                                        std::sync::mpsc::channel::<io::Result<(i32, Vec<String>)>>();
                                                    std::thread::spawn(move || {
                                                        let scrubber =
                                                            gitspace_workspace::SecretScrubber::from_credentials(&creds);
                                                        let cancel = Arc::new(AtomicBool::new(false));
                                                        let res = gitspace_workspace::execute_remote_op(
                                                            &srv_cfg,
                                                            &creds,
                                                            &CdToolOverrides::default(),
                                                            &scrubber,
                                                            RemoteOpKind::Status,
                                                            &cancel,
                                                        );
                                                        let _ = tx.send(res);
                                                    });
                                                    let st_done = st_test.clone();
                                                    let o_done = test_owner.clone();
                                                    cx.spawn(async move |cx| {
                                                        loop {
                                                            cx.background_executor()
                                                                .timer(Duration::from_millis(120))
                                                                .await;
                                                            if let Ok(res) = rx.try_recv() {
                                                                cx.update(|cx| {
                                                                    *st_done.borrow_mut() = match res {
                                                                        Ok((0, lines)) => format!(
                                                                            "连接与状态探测成功（返回 {} 行）",
                                                                            lines.len()
                                                                        ),
                                                                        Ok((code, lines)) => {
                                                                            let tail = lines
                                                                                .last()
                                                                                .map(|s| s.as_str())
                                                                                .unwrap_or("无输出");
                                                                            format!(
                                                                                "已连通但命令退出码 {code} · {tail}"
                                                                            )
                                                                        }
                                                                        Err(e) => format!(
                                                                            "连接测试失败 · {e}"
                                                                        ),
                                                                    };
                                                                    let _ = o_done.update(
                                                                        cx,
                                                                        |_, cx| cx.notify(),
                                                                    );
                                                                });
                                                                break;
                                                            }
                                                        }
                                                    })
                                                    .detach();
                                                }),
                                        ),
                                ),
                        )
                        // 卡片 3：目录、脚本与健康探针
                        .child(
                            v_flex()
                                .w_full()
                                .p_3()
                                .gap_2p5()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .child(card_hdr(
                                    "folder-git-2",
                                    "目录、脚本与运维模板",
                                    "远端路径与本地回退脚本",
                                ))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("服务器上传暂存目录", &upload_dir_in)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("服务器应用目录（可选）", &app_dir_in)),
                                        ),
                                )
                                .child(field("服务器部署脚本路径（绝对路径）", &rscript_in))
                                .child(field("服务器部署脚本参数模板", &rargs_in))
                                .child(field("部署后 HTTP 健康检查 URL（可选）", &health_in))
                                .child(
                                    div()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(card_border)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t_dlg.muted_foreground)
                                        .child("本地发布脚本回退（未填写服务器 Host 时生效）"),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_end()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("默认本地发布脚本路径", &script_in)),
                                        )
                                        .child(
                                            Button::new("cicd-env-pick-ls")
                                                .small()
                                                .outline()
                                                .label("选取…")
                                                .on_click(move |_, w, cx| {
                                                    let inp = pk_ls_in.clone();
                                                    let _ = o_pk_ls.update(cx, |v, cx| {
                                                        v.pick_path_into_input(
                                                            inp,
                                                            true,
                                                            false,
                                                            "选择本地发布脚本",
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("cicd-env-view-ls")
                                                .small()
                                                .outline()
                                                .label("查看")
                                                .on_click(move |_, w, cx| {
                                                    let raw = view_ls_in
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_owned();
                                                    if raw.is_empty() {
                                                        return;
                                                    }
                                                    let _ = o_view_ls.update(cx, |v, cx| {
                                                        v.open_bash_script_editor(
                                                            PathBuf::from(raw),
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        ),
                                )
                                .child(field("默认本地参数模板", &args_in)),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-env-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-env-save")
                                .small()
                                .primary()
                                .label("保存环境")
                                .on_click(move |_, w, cx| {
                                    let name = n.read(cx).value().trim().to_owned();
                                    let cfg_p = c.read(cx).value().trim().to_owned();
                                    let pfx = normalize_conf_prefix(
                                        pf.read(cx).value().trim(),
                                        &env_id_for_save,
                                    );
                                    let script = s.read(cx).value().trim().to_owned();
                                    let args = split_argv(&a.read(cx).value());
                                    let prod = prod_s.get();
                                    let r600 = mode_s.get();

                                    let host = hi.read(cx).value().trim().to_owned();
                                    let port = pi
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<u16>()
                                        .ok()
                                        .filter(|&v| v > 0)
                                        .unwrap_or(22);
                                    let user = ui.read(cx).value().trim().to_owned();
                                    let kp = ki.read(cx).value().trim().to_owned();
                                    let ssh_pw = spw.read(cx).value().to_string();
                                    let sudo_pw = sdpw.read(cx).value().to_string();
                                    let upload_dir = udi.read(cx).value().trim().to_owned();
                                    let app_dir = adi.read(cx).value().trim().to_owned();
                                    let rscript = rsi.read(cx).value().trim().to_owned();
                                    let rargs = split_argv(&rai.read(cx).value());
                                    let health_url = hli.read(cx).value().trim().to_owned();
                                    let auth_mode = if pw_mode_s.get() {
                                        SshAuthMode::Password
                                    } else {
                                        SshAuthMode::Key
                                    };
                                    let use_sudo_val = sudo_s.get();
                                    let keep_val = keep_s.get();

                                    let server_opt = if !host.is_empty() {
                                        let srv_cfg = ServerSshConfig {
                                            host,
                                            port,
                                            user,
                                            auth_mode,
                                            ssh_key_path: (!kp.is_empty()).then_some(kp.clone()),
                                            use_sudo: use_sudo_val,
                                            conf_prefix: pfx.clone(),
                                            remote_app_dir: app_dir,
                                            remote_upload_dir: if upload_dir.is_empty() {
                                                "/tmp".into()
                                            } else {
                                                upload_dir
                                            },
                                            keep_uploaded_artifact: keep_val,
                                            remote_script: rscript,
                                            remote_script_args: rargs,
                                            preflight_cmd: preflight_for_save.clone(),
                                            health_check_url: (!health_url.is_empty())
                                                .then_some(health_url),
                                            health_timeout_secs: existing_timeout,
                                            remote_ops: ops_for_save.clone(),
                                        };
                                        if let Err(e) = validate_server_ssh_config(&srv_cfg) {
                                            let _ = owner.update(cx, |v, cx| {
                                                v.error =
                                                    Some(format!("服务器配置校验失败 · {e}"));
                                                cx.notify();
                                            });
                                            return;
                                        }
                                        if !cfg_p.is_empty() {
                                            let creds = EnvServerCredentials {
                                                ssh_password: (!ssh_pw.is_empty())
                                                    .then_some(ssh_pw),
                                                sudo_password: (!sudo_pw.is_empty())
                                                    .then_some(sudo_pw),
                                                ssh_key_path: (!kp.is_empty()).then_some(kp),
                                            };
                                            if let Err(e) = sync_env_to_conf(
                                                Path::new(&cfg_p),
                                                &pfx,
                                                &srv_cfg,
                                                &creds,
                                                true,
                                            ) {
                                                let _ = owner.update(cx, |v, cx| {
                                                    v.error = Some(format!(
                                                        "同步外部 0600 .conf 失败 · {e}"
                                                    ));
                                                    cx.notify();
                                                });
                                                return;
                                            }
                                        }
                                        Some(srv_cfg)
                                    } else {
                                        None
                                    };

                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(e) = ops.cicd.config.environments.get_mut(idx)
                                        {
                                            if !name.is_empty() {
                                                e.name = name;
                                            }
                                            e.production = prod;
                                            e.require_0600 = r600;
                                            e.config_path = (!cfg_p.is_empty()).then_some(cfg_p);
                                            e.deploy_script = (!script.is_empty()).then_some(script);
                                            e.deploy_args = args;
                                            e.server = server_opt;
                                        }
                                        v.persist_cicd_config("已保存环境与服务器 CD 配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开本机构建资源预算与日志/产物/部署仓库目录弹窗。
    pub(in crate::preview) fn edit_cicd_resources(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((res, log_dir, artifact_dir, repos_root, fail_fast_init, dirty_init)) =
            self.ops.as_ref().map(|o| {
                (
                    o.cicd.config.resources.clone(),
                    o.cicd.config.log_dir.clone(),
                    o.cicd.config.artifact_dir.clone(),
                    o.cicd.config.deploy_repos_root.clone(),
                    o.cicd.config.fail_fast,
                    o.cicd.config.dirty_branch_policy,
                )
            })
        else {
            return;
        };
        let jobs_in = cx.new(|cx| InputState::new(w, cx).default_value(res.build_jobs.to_string()));
        let upload_jobs_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.upload_jobs.to_string()));
        let workers_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.build_workers.to_string()));
        let node_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.node_heap_mb.to_string()));
        let jvm_in = cx.new(|cx| InputState::new(w, cx).default_value(res.jvm_heap_mb.to_string()));
        let log_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(log_dir.unwrap_or_default())
                .placeholder("留空使用工作区默认日志目录（cicd-logs）")
        });
        let art_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(artifact_dir.unwrap_or_default())
                .placeholder("留空使用工作区默认产物目录（cicd-artifacts）")
        });
        let repos_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(repos_root.unwrap_or_default())
                .placeholder("可选独立部署仓库根目录（如 deploy/repos）")
        });
        let bg_nice = std::rc::Rc::new(std::cell::Cell::new(res.background_nice));
        let fail_fast_state = std::rc::Rc::new(std::cell::Cell::new(fail_fast_init));
        let dirty_state = std::rc::Rc::new(std::cell::Cell::new(dirty_init));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, bg_s, ff_s, dr_s) = (
                owner.clone(),
                bg_nice.clone(),
                fail_fast_state.clone(),
                dirty_state.clone(),
            );
            let (o_pk1, o_pk2, o_pk3) = (owner.clone(), owner.clone(), owner.clone());
            let (od1, od2, od3) = (owner.clone(), owner.clone(), owner.clone());
            let (dr_c1, dr_c2, dr_c3) = (dr_s.clone(), dr_s.clone(), dr_s.clone());
            let ff_c = ff_s.clone();
            let dirty_cur = dr_s.get();
            let (jb, ujb, wk, nd, jv, ld, ad, rd) = (
                jobs_in.clone(),
                upload_jobs_in.clone(),
                workers_in.clone(),
                node_in.clone(),
                jvm_in.clone(),
                log_dir_in.clone(),
                art_dir_in.clone(),
                repos_dir_in.clone(),
            );
            let (pk_ld, pk_ad, pk_rd) =
                (log_dir_in.clone(), art_dir_in.clone(), repos_dir_in.clone());
            let b_c = bg_s.clone();
            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(Input::new(input).small())
            };
            dialog
                .title("构建资源预算与目录设置")
                .description("控制并发目标数、Node / JVM 堆、后台优先级及日志/产物/部署仓库目录。")
                .width(px(580.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field("并行目标数 build_jobs（1–8）", &jobs_in)),
                                )
                                .child(div().flex_1().child(field(
                                    "并行上传数 upload_jobs（1–6）",
                                    &upload_jobs_in,
                                ))),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field("工具线程数（1–8）", &workers_in)),
                                )
                                .child(div().flex_1().child(field("Node 堆 MiB", &node_in)))
                                .child(div().flex_1().child(field("JVM 堆 MiB", &jvm_in))),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field("构建日志目录（可选绝对路径）", &log_dir_in)),
                                )
                                .child(
                                    Button::new("cicd-res-pick-log")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pk_ld.clone();
                                            let _ = o_pk1.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择构建日志目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(
                                    div().flex_1().child(field(
                                        "构建产物留存目录（可选绝对路径）",
                                        &art_dir_in,
                                    )),
                                )
                                .child(
                                    Button::new("cicd-res-pick-art")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pk_ad.clone();
                                            let _ = o_pk2.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择构建产物留存目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(div().flex_1().child(field(
                                    "独立部署仓库根目录（可选绝对路径）",
                                    &repos_dir_in,
                                )))
                                .child(
                                    Button::new("cicd-res-pick-repos")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pk_rd.clone();
                                            let _ = o_pk3.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择独立部署仓库根目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .pt_1()
                                .items_center()
                                .child(
                                    Switch::new("cicd-res-nice")
                                        .checked(bg_s.get())
                                        .on_click(move |checked, w, _| {
                                            b_c.set(*checked);
                                            w.refresh();
                                        }),
                                )
                                .child(div().text_xs().child("后台低优先级调度（nice -n 10）")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Switch::new("cicd-res-fail-fast")
                                        .checked(ff_s.get())
                                        .on_click(move |checked, w, _| {
                                            ff_c.set(*checked);
                                            w.refresh();
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .child("原子整体构建（失败即自动中止其余目标）"),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("构建分支未提交变更处理（工作区默认）"),
                                )
                                .child(
                                    shell::segmented_wrap(cx)
                                        .child(
                                            shell::segmented_item(
                                                "cicd-res-dirty-fail",
                                                dirty_cur == DirtyBranchPolicy::Fail,
                                                cx,
                                            )
                                            .child("直接失败")
                                            .on_click(move |_, w, cx| {
                                                dr_c1.set(DirtyBranchPolicy::Fail);
                                                let _ = od1.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                        )
                                        .child(
                                            shell::segmented_item(
                                                "cicd-res-dirty-discard",
                                                dirty_cur == DirtyBranchPolicy::DiscardAndContinue,
                                                cx,
                                            )
                                            .child("丢弃变更继续")
                                            .on_click(move |_, w, cx| {
                                                dr_c2.set(DirtyBranchPolicy::DiscardAndContinue);
                                                let _ = od2.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                        )
                                        .child(
                                            shell::segmented_item(
                                                "cicd-res-dirty-keep",
                                                dirty_cur == DirtyBranchPolicy::KeepAndBuild,
                                                cx,
                                            )
                                            .child("保留按磁盘构建")
                                            .on_click(move |_, w, cx| {
                                                dr_c3.set(DirtyBranchPolicy::KeepAndBuild);
                                                let _ = od3.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                        ),
                                )
                                .when(dirty_cur == DirtyBranchPolicy::DiscardAndContinue, |col| {
                                    col.child(shell::dialog_notice(
                                        "triangle-alert",
                                        "选择「丢弃变更继续」将在构建前执行 git reset --hard 与 git clean -fd（保留 .gitignore 文件与 .env）。",
                                        shell::Tone::Warning,
                                        cx,
                                    ))
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-res-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-res-save")
                                .small()
                                .primary()
                                .label("应用")
                                .on_click(move |_, w, cx| {
                                    let jobs = jb
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(1)
                                        .clamp(1, 8);
                                    let upload_jobs = ujb
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2)
                                        .clamp(1, 6);
                                    let workers = wk
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2)
                                        .clamp(1, 8);
                                    let node_mb = nd
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(4096)
                                        .clamp(512, 16384);
                                    let jvm_mb = jv
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2048)
                                        .clamp(512, 8192);
                                    let log_dir_val = ld.read(cx).value().trim().to_owned();
                                    let art_dir_val = ad.read(cx).value().trim().to_owned();
                                    let repos_dir_val = rd.read(cx).value().trim().to_owned();
                                    let nice = bg_s.get();
                                    let fail_fast = ff_s.get();
                                    let dirty_pol = dr_s.get();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.resources = CicdResources {
                                                build_jobs: jobs,
                                                upload_jobs,
                                                build_workers: workers,
                                                node_heap_mb: node_mb,
                                                jvm_heap_mb: jvm_mb,
                                                background_nice: nice,
                                                use_cache: res.use_cache,
                                            };
                                            ops.cicd.config.fail_fast = fail_fast;
                                            ops.cicd.config.dirty_branch_policy = dirty_pol;
                                            ops.cicd.config.log_dir =
                                                (!log_dir_val.is_empty()).then_some(log_dir_val);
                                            ops.cicd.config.artifact_dir =
                                                (!art_dir_val.is_empty()).then_some(art_dir_val);
                                            ops.cicd.config.deploy_repos_root = (!repos_dir_val
                                                .is_empty())
                                            .then_some(repos_dir_val);
                                        }
                                        v.persist_cicd_config("已更新构建资源预算与目录设置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 构建右侧「CI/CD 运行历史」抽屉内容，点击任意记录即可加载回看。
    pub(in crate::preview) fn build_cicd_history_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let t = cx.theme();
        let runs = self
            .ops
            .as_ref()
            .map(|o| o.cicd.runs.clone())
            .unwrap_or_default();
        let mut body = v_flex().w_full().gap_2();
        if runs.is_empty() {
            body = body.child(
                div()
                    .py_6()
                    .text_center()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("暂无运行历史记录"),
            );
        } else {
            for (hidx, rec) in runs.iter().enumerate() {
                let rec_clone = rec.clone();
                let o = owner.clone();
                let failed_name = rec
                    .targets
                    .iter()
                    .find(|x| x.stage == TargetStage::Failed)
                    .map(|x| x.label.clone());
                body = body.child(
                    v_flex()
                        .id(("cicd-drawer-hist", hidx))
                        .w_full()
                        .p_2p5()
                        .gap_1()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if !rec.passed && !rec.cancelled {
                            t.danger.opacity(0.32)
                        } else {
                            t.border
                        })
                        .bg(t.muted.opacity(0.14))
                        .cursor_pointer()
                        .hover(|s| s.border_color(t.primary.opacity(0.5)))
                        .on_click(move |_, _, cx| {
                            let rc = rec_clone.clone();
                            let _ = o.update(cx, |v, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.active_run = Some(rc.clone());
                                    o.cicd.live_targets = rc.targets.clone();
                                    o.cicd.live_logs = rc.log_tail.clone();
                                    o.cicd.reset_log_tabs();
                                    o.cicd.sync_open_log_repos();
                                    if !rc.passed
                                        && !rc.cancelled
                                        && let Some(failed) = rc
                                            .targets
                                            .iter()
                                            .find(|t| t.stage == TargetStage::Failed)
                                        && let Some((stage, _)) = failed_log_stage_for(failed)
                                    {
                                        o.cicd.open_repo_log_tab(&failed.id, Some(stage));
                                    } else {
                                        o.cicd.log_follow = true;
                                        o.cicd.log_just_jumped = true;
                                        o.cicd.log_scroll.scroll_to_bottom();
                                    }
                                    cx.notify();
                                }
                            });
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(shell::badge(
                                    if rec.passed {
                                        "通过"
                                    } else if rec.cancelled {
                                        "中止"
                                    } else {
                                        "失败"
                                    },
                                    if rec.passed {
                                        shell::Tone::Success
                                    } else if rec.cancelled {
                                        shell::Tone::Warning
                                    } else {
                                        shell::Tone::Danger
                                    },
                                    cx,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(format!("{} · {}", rec.env_name, rec.mode.label())),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.))
                                        .text_color(t.muted_foreground)
                                        .child(format!("{} 仓", rec.targets.len())),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .child(rec.started_at.clone()),
                        )
                        .when_some(failed_name, |v, fnm| {
                            v.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.danger)
                                    .child(format!("失败目标：{fnm}")),
                            )
                        }),
                );
            }
        }
        (
            format!("CI/CD 运行历史 ({})", runs.len()),
            420.0,
            body.into_any_element(),
        )
    }

    /// 构建右侧「部署服务器详情」抽屉内容，集中展示 SSH/SCP 配置与路径。
    pub(in crate::preview) fn build_cicd_server_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let t = cx.theme();
        let (env_name, pv, local_script, busy) = match self.ops.as_ref() {
            Some(ops) => (
                ops.cicd
                    .current_env()
                    .map(|e| e.name.clone())
                    .unwrap_or_else(|| "当前环境".into()),
                ops.cicd.current_env_preview().cloned(),
                ops.cicd
                    .current_env()
                    .and_then(|e| e.deploy_script.clone())
                    .filter(|s| !s.trim().is_empty()),
                ops.cicd.running,
            ),
            None => ("当前环境".into(), None, None, false),
        };
        let o_edit = owner.clone();
        let o_script = owner.clone();
        let o_ops = owner;
        let mut body = v_flex().w_full().gap_3();
        if let Some(pv) = &pv {
            let s = &pv.server;
            let fields = vec![
                (
                    0,
                    "连接地址",
                    format!("{}@{}:{}", s.user.trim(), s.host.trim(), s.port),
                ),
                (
                    1,
                    "认证方式",
                    format!(
                        "{}{}",
                        s.auth_mode.label(),
                        if s.use_sudo { " + sudo" } else { "" }
                    ),
                ),
                (2, "上传目录", s.remote_upload_dir.clone()),
                (3, "应用目录", s.remote_app_dir.clone()),
                (4, "远端脚本", s.remote_script.clone()),
            ];
            body = body.child(
                v_flex()
                    .w_full()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .children(
                        fields
                            .into_iter()
                            .map(|(i, k, v)| shell::field(i, k, v, cx)),
                    ),
            );
            body = body.child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(shell::badge(
                        if pv.from_conf_fallback {
                            "识别自 .conf"
                        } else {
                            "原生 SSH/SCP"
                        },
                        if pv.from_conf_fallback {
                            shell::Tone::Warning
                        } else {
                            shell::Tone::Primary
                        },
                        cx,
                    ))
                    .when(pv.conf_exists, |r| {
                        r.child(shell::badge(
                            if pv.conf_is_0600 { "0600" } else { "非 0600" },
                            if pv.conf_is_0600 {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Danger
                            },
                            cx,
                        ))
                    })
                    .when(pv.has_ssh_password, |r| {
                        r.child(shell::badge("SSH 密码已配", shell::Tone::Success, cx))
                    }),
            );
        } else {
            body = body.child(shell::dialog_notice(
                "circle-alert",
                "当前环境尚未配置原生 SSH/SCP 服务器信息。",
                shell::Tone::Warning,
                cx,
            ));
        }
        if let Some(ls) = local_script {
            body = body.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.18))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("关联本地发布脚本"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .whitespace_normal()
                            .child(ls.clone()),
                    )
                    .child(
                        Button::new("drawer-srv-open-script")
                            .xsmall()
                            .outline()
                            .label("查看脚本")
                            .on_click(move |_, w, cx| {
                                let _ = o_script.update(cx, |v, cx| {
                                    v.open_bash_script_editor(PathBuf::from(&ls), w, cx);
                                });
                            }),
                    ),
            );
        }
        body = body.child(
            h_flex()
                .w_full()
                .gap_2()
                .child(
                    Button::new("drawer-srv-ops")
                        .small()
                        .outline()
                        .label("打开运维台")
                        .disabled(pv.is_none())
                        .on_click(move |_, _, cx| {
                            let _ = o_ops.update(cx, |_, cx| {
                                cx.emit(WorkspaceEvent::OpenRightDrawer(
                                    spatial::DrawerKind::RemoteOps,
                                ));
                            });
                        }),
                )
                .child(
                    Button::new("drawer-srv-edit")
                        .small()
                        .primary()
                        .flex_1()
                        .disabled(busy)
                        .label("编辑服务器与环境配置")
                        .on_click(move |_, w, cx| {
                            let _ = o_edit.update(cx, |v, cx| v.edit_cicd_env(w, cx));
                        }),
                ),
        );
        (
            format!("部署环境详情 · {env_name}"),
            420.0,
            body.into_any_element(),
        )
    }

    /// 构建右侧「服务器运维台」抽屉内容，支持按模块查看状态、备份回滚、日志及快捷启停。
    pub(in crate::preview) fn build_remote_ops_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let t = cx.theme();
        let Some(ops) = self.ops.as_ref() else {
            return (
                "服务器运维台".into(),
                480.0,
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("尚未载入工作区运维状态")
                    .into_any_element(),
            );
        };
        let state = &ops.cicd;
        let env_name = state
            .current_env()
            .map(|e| e.name.clone())
            .unwrap_or_else(|| "当前环境".into());
        let pv = state.current_env_preview().cloned();
        let manual_lock = ops.manual;
        let busy = state.running || state.remote_ops_busy;
        let active_tab = state.remote_ops_tab;
        let active_mod = state.remote_ops_module.clone();
        let target_arg = state.remote_ops_target.clone();
        let target_suggestions: Vec<String> = if active_mod == "service" {
            vec!["app".into(), "nginx".into()]
        } else {
            state
                .config
                .targets
                .iter()
                .map(|tg| tg.id.clone())
                .take(8)
                .collect()
        };

        let mut body = v_flex().w_full().gap_3();
        if let Some(pv) = &pv {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.22))
                    .child(shell::icon("server").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .child(format!(
                                "{}@{}:{}",
                                pv.server.user.trim(),
                                pv.server.host.trim(),
                                pv.server.port
                            )),
                    )
                    .child(shell::badge(
                        if pv.conf_is_0600 {
                            "0600"
                        } else {
                            "待核权限"
                        },
                        if pv.conf_is_0600 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Warning
                        },
                        cx,
                    )),
            );
        } else {
            body = body.child(shell::dialog_notice(
                "circle-alert",
                "当前环境未识别到原生 SSH/SCP 配置，请先编辑服务器配置。",
                shell::Tone::Warning,
                cx,
            ));
        }

        // 顶部 4 分类标签
        body = body.child(
            shell::segmented_wrap(cx).children(
                [
                    (0u8, "服务状态"),
                    (1u8, "备份与回滚"),
                    (2u8, "服务日志"),
                    (3u8, "快捷启停"),
                ]
                .into_iter()
                .map(|(tab_i, label)| {
                    let o = owner.clone();
                    shell::segmented_item(("rops-tab", tab_i as usize), active_tab == tab_i, cx)
                        .child(label)
                        .on_click(move |_, _, cx| {
                            let _ = o.update(cx, |v, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.cicd.remote_ops_tab = tab_i;
                                    cx.notify();
                                }
                            });
                        })
                }),
            ),
        );

        // 模块选择：jar / frontend / service
        body = body.child(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(div().text_xs().text_color(t.muted_foreground).child("模块"))
                .child(
                    shell::segmented_wrap(cx).children(
                        [("jar", "JAR"), ("frontend", "前端"), ("service", "服务")]
                            .into_iter()
                            .map(|(m, label)| {
                                let is_sel = active_mod == m;
                                let o = owner.clone();
                                shell::segmented_item(
                                    SharedString::from(format!("rops-mod-{m}")),
                                    is_sel,
                                    cx,
                                )
                                .child(label)
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.remote_ops_module = m.into();
                                            cx.notify();
                                        }
                                    });
                                })
                            }),
                    ),
                ),
        );

        // 快捷目标选择（供 frontend/rollback 等带目标参数的命令复用）
        if !target_suggestions.is_empty() {
            body = body.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.muted_foreground)
                                    .child(if target_arg.is_empty() {
                                        "目标参数：默认全部（点选下方目标可限定）".to_owned()
                                    } else {
                                        format!("目标参数：{target_arg}")
                                    }),
                            )
                            .when(!target_arg.is_empty(), |r| {
                                let o_clr = owner.clone();
                                r.child(
                                    Button::new("rops-clear-target")
                                        .xsmall()
                                        .ghost()
                                        .label("清除")
                                        .on_click(move |_, _, cx| {
                                            let _ = o_clr.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops {
                                                    ops.cicd.remote_ops_target.clear();
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(h_flex().w_full().gap_1().flex_wrap().children(
                        target_suggestions.into_iter().enumerate().map(|(ti, tid)| {
                            let selected = target_arg == tid;
                            let o = owner.clone();
                            let tid_set = tid.clone();
                            Button::new(("rops-tgt", ti))
                                .xsmall()
                                .when(selected, |b| b.primary())
                                .when(!selected, |b| b.outline())
                                .label(tid)
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.remote_ops_target = tid_set.clone();
                                            cx.notify();
                                        }
                                    });
                                })
                        }),
                    )),
            );
        }

        // 动作按钮区
        let mk_cmd = |id: &'static str,
                      label: &'static str,
                      icon_name: &'static str,
                      primary: bool,
                      danger: bool,
                      disabled: bool,
                      op: RemoteOpKind| {
            let o = owner.clone();
            Button::new(id)
                .small()
                .when(primary && !danger, |b| b.primary())
                .when(danger, |b| b.danger())
                .when(!primary && !danger, |b| b.outline())
                .icon(shell::icon(icon_name).size(px(12.)))
                .label(label)
                .disabled(disabled || busy || pv.is_none())
                .on_click(move |_, w, cx| {
                    let op_c = op.clone();
                    let _ = o.update(cx, |v, cx| v.run_remote_quick_op(op_c, w, cx));
                })
        };
        let opt_target = (!target_arg.trim().is_empty()).then(|| target_arg.trim().to_owned());
        let mod_name = active_mod.clone();
        let action_row = match active_tab {
            0 => h_flex()
                .gap_2()
                .flex_wrap()
                .child(mk_cmd(
                    "rops-status",
                    "查询总状态",
                    "activity",
                    true,
                    false,
                    false,
                    RemoteOpKind::Status,
                ))
                .child(mk_cmd(
                    "rops-mod-status",
                    "模块状态",
                    "server",
                    false,
                    false,
                    false,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name,
                        action: "status".into(),
                        target: opt_target,
                        extra: None,
                    },
                )),
            1 => {
                let o_rb = owner.clone();
                let o_mrb = owner.clone();
                let mrb_mod = mod_name.clone();
                let mrb_tgt = opt_target.clone();
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(mk_cmd(
                        "rops-backups",
                        "列出全部备份",
                        "clock",
                        true,
                        false,
                        false,
                        RemoteOpKind::ListBackups,
                    ))
                    .child(mk_cmd(
                        "rops-mod-backups",
                        "模块备份列表",
                        "layers",
                        false,
                        false,
                        false,
                        RemoteOpKind::ModuleCommand {
                            module: mod_name,
                            action: "list-backups".into(),
                            target: opt_target,
                            extra: None,
                        },
                    ))
                    .child(
                        Button::new("rops-mod-rollback-dlg")
                            .small()
                            .outline()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .label("模块回滚…")
                            .disabled(manual_lock || busy || pv.is_none())
                            .on_click(move |_, w, cx| {
                                let m = mrb_mod.clone();
                                let t = mrb_tgt.clone();
                                let _ = o_mrb.update(cx, |v, cx| {
                                    v.open_module_rollback_dialog(m, t, w, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("rops-rollback-dlg")
                            .small()
                            .danger()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .label("回滚指定版本…")
                            .disabled(manual_lock || busy || pv.is_none())
                            .on_click(move |_, w, cx| {
                                let _ = o_rb.update(cx, |v, cx| v.open_rollback_dialog(w, cx));
                            }),
                    )
            }
            2 => h_flex()
                .gap_2()
                .flex_wrap()
                .child(mk_cmd(
                    "rops-logs",
                    "查看近期服务日志",
                    "file-text",
                    true,
                    false,
                    false,
                    RemoteOpKind::ServiceLogs,
                ))
                .child(mk_cmd(
                    "rops-mod-logs",
                    "模块日志",
                    "square-terminal",
                    false,
                    false,
                    false,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name,
                        action: "logs".into(),
                        target: opt_target,
                        extra: None,
                    },
                )),
            _ => h_flex()
                .gap_2()
                .flex_wrap()
                .child(mk_cmd(
                    "rops-start",
                    "启动",
                    "play",
                    false,
                    false,
                    manual_lock,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name.clone(),
                        action: "start".into(),
                        target: opt_target.clone(),
                        extra: None,
                    },
                ))
                .child(mk_cmd(
                    "rops-restart",
                    "重启",
                    "refresh-cw",
                    true,
                    false,
                    manual_lock,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name.clone(),
                        action: "restart".into(),
                        target: opt_target.clone(),
                        extra: None,
                    },
                ))
                .child(mk_cmd(
                    "rops-stop",
                    "停止",
                    "square",
                    false,
                    true,
                    manual_lock,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name,
                        action: "stop".into(),
                        target: opt_target,
                        extra: None,
                    },
                )),
        };
        body = body.child(action_row);

        if manual_lock && matches!(active_tab, 1 | 3) {
            body = body.child(shell::dialog_notice(
                "shield",
                "当前处于人工验收保护期，回滚与启停操作已拦截。",
                shell::Tone::Warning,
                cx,
            ));
        }

        // ANSI 净化输出窗口
        let exit_badge = state.remote_ops_exit.map(|code| {
            shell::badge(
                format!("退出码 {code}"),
                if code == 0 {
                    shell::Tone::Success
                } else {
                    shell::Tone::Danger
                },
                cx,
            )
        });
        let copy_out = state.remote_ops_output.join("\n");
        let o_clr_out = owner.clone();
        let mut out_box = v_flex()
            .id("rops-output-scroll")
            .w_full()
            .min_h(px(220.))
            .max_h(px(420.))
            .overflow_y_scroll()
            .track_scroll(&state.remote_ops_scroll)
            .p_2p5()
            .pr(px(16.))
            .gap(px(2.))
            .font_family(t.mono_font_family.clone())
            .text_xs()
            .line_height(px(17.))
            .bg(t.muted.opacity(0.24));
        if state.remote_ops_output.is_empty() {
            out_box = out_box.child(
                div()
                    .text_color(t.muted_foreground)
                    .child("选择上方操作按钮执行远端运维命令，输出自动脱敏并去除 ANSI 控制符。"),
            );
        } else {
            for line in &state.remote_ops_output {
                out_box = out_box.child(div().whitespace_normal().child(line.clone()));
            }
        }
        let o_scroll_out = owner;
        let out_panel = div().relative().w_full().child(out_box).child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&state.remote_ops_scroll)
                    .id("rops-output-vbar")
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        );
        body = body.child(
            v_flex()
                .w_full()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(t.border.opacity(0.7))
                        .bg(t.muted.opacity(0.32))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child("执行输出"),
                        )
                        .when(state.remote_ops_busy, |r| r.child(Spinner::new().xsmall()))
                        .when_some(exit_badge, |r, b| r.child(b))
                        .child(div().flex_1())
                        .child(
                            Button::new("rops-scroll-bottom")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("arrow-down").size(px(11.)))
                                .label("最新")
                                .tooltip("跳转到输出底部")
                                .on_click(move |_, _, cx| {
                                    let _ = o_scroll_out.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.remote_ops_scroll.scroll_to_bottom();
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                        .child(
                            Button::new("rops-copy-out")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("copy").size(px(11.)))
                                .tooltip("复制全部输出")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_out.clone(),
                                    ));
                                }),
                        )
                        .child(
                            Button::new("rops-clear-out")
                                .xsmall()
                                .ghost()
                                .label("清空")
                                .on_click(move |_, _, cx| {
                                    let _ = o_clr_out.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.remote_ops_output.clear();
                                            ops.cicd.remote_ops_exit = None;
                                            cx.notify();
                                        }
                                    });
                                }),
                        ),
                )
                .child(out_panel),
        );

        (
            format!("服务器运维台 · {env_name}"),
            480.0,
            body.into_any_element(),
        )
    }

    /// 渲染「CI/CD」一级子视图（支持「编排态 ↔ 战情态」双态画布、5 阶段流光步进轨与侧滑抽屉）。
    pub(super) fn cicd_body(
        &self,
        ops: &Ops,
        top_bar: Div,
        filter: Stateful<Div>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &ops.cicd;
        let tab_bar = shell::segmented_wrap(cx).children(
            [
                ("cicd-tab-local", "本地流水线", CicdTab::Local),
                ("cicd-tab-remote", "远端流水线", CicdTab::Remote),
            ]
            .into_iter()
            .map(|(id, label, tab)| {
                shell::segmented_item(id, state.tab == tab, cx)
                    .child(label)
                    .when(state.tab != tab, |el| {
                        el.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.tab = tab;
                                cx.notify();
                            }
                        }))
                    })
            }),
        );
        if state.tab == CicdTab::Remote {
            let main = shell::pane(cx)
                .child(top_bar)
                .child(shell::toolbar(cx).child(tab_bar).child(div().flex_1()))
                .child(filter);
            return self.pipeline_body(ops, main, cx);
        }

        let busy = state.running;
        let env = state.current_env();
        let is_prod = env.is_some_and(|e| e.production);

        // 动作工具栏：环境选择（内嵌设置按钮）+ 模式切换 + 紧凑工具组 + 执行按钮
        let env_pills = shell::segmented_wrap(cx)
            .children(state.config.environments.iter().enumerate().map(|(i, e)| {
                let active = i == state.active_env;
                let prod = e.production;
                shell::segmented_item(("cicd-env", i), active, cx)
                    .gap_1()
                    .when(prod, |el| {
                        el.child(
                            div()
                                .size(px(6.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(cx.theme().warning),
                        )
                    })
                    .child(e.name.clone())
                    .when(busy, |el| el.opacity(0.6))
                    .when(!active && !busy, |el| {
                        el.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.active_env = i;
                                cx.notify();
                            }
                        }))
                    })
            }))
            .child(div().px(px(2.)).child(shell::divider_v(cx)))
            .child(
                Button::new("cicd-env-edit")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("settings").size(px(12.)))
                    .tooltip("配置当前环境发布脚本与 0600 校验")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
            );
        let failed_only_ids: BTreeSet<String> = state
            .live_targets
            .iter()
            .filter(|t| t.stage == TargetStage::Failed)
            .map(|t| t.id.clone())
            .collect();
        let skipped_only_ids: BTreeSet<String> = state
            .live_targets
            .iter()
            .filter(|t| t.stage == TargetStage::Skipped)
            .map(|t| t.id.clone())
            .collect();
        let has_clearable_status = !state.live_targets.is_empty() || state.active_run.is_some();
        let mut tools_group = h_flex()
            .h(px(29.))
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .px(px(3.))
            .rounded(px(7.))
            .border_1()
            .border_color(cx.theme().border.opacity(0.60))
            .bg(cx.theme().muted.opacity(0.42))
            .child(
                Button::new("cicd-res-edit")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("cpu").size(px(12.)))
                    .label(format!(
                        "并发 {} · {}G/{}G",
                        state.config.resources.build_jobs.clamp(1, 8),
                        state.config.resources.node_heap_mb / 1024,
                        state.config.resources.jvm_heap_mb / 1024
                    ))
                    .tooltip(format!(
                        "构建并发 {} · Node 堆 {}G · JVM 堆 {}G（点击调整）",
                        state.config.resources.build_jobs.clamp(1, 8),
                        state.config.resources.node_heap_mb / 1024,
                        state.config.resources.jvm_heap_mb / 1024
                    ))
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_resources(w, cx))),
            )
            .child(shell::divider_v(cx))
            .child(
                Button::new("cicd-toolchain")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("wrench").size(px(12.)))
                    .label("工具链")
                    .tooltip("查看登录 Shell 与 mise 工具链状态，按需用 mise 安装开发工具")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.open_toolchain_dialog(w, cx))),
            )
            .child(shell::divider_v(cx))
            .child(
                Button::new("cicd-pipeline-orch")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("layers").size(px(12.)))
                    .label("流水线")
                    .tooltip("配置发布阶段、目标顺序、依赖关系与 mise 任务编排")
                    .disabled(busy)
                    .on_click(
                        cx.listener(|v, _, w, cx| v.open_pipeline_orchestration_dialog(w, cx)),
                    ),
            )
            .child(shell::divider_v(cx))
            .child(
                Button::new("cicd-bash-scripts")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("square-terminal").size(px(12.)))
                    .label(format!("脚本 ({})", state.bash_scripts.len()))
                    .tooltip("查看、编辑、新建、扫描并受控运行工作区外部独立 Bash 部署脚本")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.open_bash_scripts_dialog(w, cx))),
            );
        if state.current_env_preview().is_some() {
            tools_group = tools_group.child(shell::divider_v(cx)).child(
                Button::new("cicd-remote-ops")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("globe").size(px(12.)))
                    .label("运维")
                    .tooltip("打开右侧服务器运维台（状态 / 备份回滚 / 日志 / 快捷启停）")
                    .disabled(busy)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(WorkspaceEvent::OpenRightDrawer(
                            spatial::DrawerKind::RemoteOps,
                        ));
                    })),
            );
        }
        let mut right_actions = h_flex().flex_shrink_0().gap_1p5().items_center();

        if busy {
            right_actions = right_actions.child(Spinner::new().xsmall()).child(
                Button::new("cicd-stop")
                    .small()
                    .danger()
                    .icon(shell::icon("square").size(px(11.)))
                    .label(if state.cancelling {
                        "正在中止…"
                    } else {
                        "立即中止"
                    })
                    .disabled(state.cancelling)
                    .tooltip("强制终止所有在途构建与传输进程组")
                    .on_click(cx.listener(|v, _, _, cx| v.abort_cicd_run(cx))),
            );
        } else {
            if has_clearable_status {
                right_actions = right_actions.child(
                    Button::new("cicd-clear-status-bar")
                        .small()
                        .ghost()
                        .icon(shell::icon("eraser").size(px(12.)))
                        .label("清除状态")
                        .tooltip("清除当前面板上保留的上次运行结果（历史记录仍保留）")
                        .on_click(cx.listener(|v, _, _, cx| v.clear_cicd_status(cx))),
                );
            }
            if !failed_only_ids.is_empty() {
                let retry_set = failed_only_ids.clone();
                right_actions = right_actions.child(
                    Button::new("cicd-retry-failed")
                        .small()
                        .outline()
                        .icon(shell::icon("rotate-ccw").size(px(12.)))
                        .label(format!("重试失败 ({})", failed_only_ids.len()))
                        .tooltip("仅重试真正失败的目标；如需重跑全部目标请直接点击「构建并发布」")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.confirm_cicd_run(
                                CicdRunMode::BuildAndDeploy,
                                Some(retry_set.clone()),
                                w,
                                cx,
                            );
                        })),
                );
            } else if !skipped_only_ids.is_empty() {
                let retry_set = skipped_only_ids.clone();
                right_actions = right_actions.child(
                    Button::new("cicd-retry-skipped")
                        .small()
                        .outline()
                        .icon(shell::icon("rotate-ccw").size(px(12.)))
                        .label(format!("重试跳过 ({})", skipped_only_ids.len()))
                        .tooltip("重新执行上次因闸门拦截而跳过的目标")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.confirm_cicd_run(
                                CicdRunMode::BuildAndDeploy,
                                Some(retry_set.clone()),
                                w,
                                cx,
                            );
                        })),
                );
            }
            right_actions = right_actions
                .child(
                    Button::new("cicd-dry-run")
                        .small()
                        .outline()
                        .label("预演")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::DryRun, None, w, cx)
                        })),
                )
                .child(
                    Button::new("cicd-build-only")
                        .small()
                        .outline()
                        .icon(shell::icon("package").size(px(12.)))
                        .label("仅构建")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::BuildOnly, None, w, cx)
                        })),
                )
                .child(
                    Button::new("cicd-deploy-only")
                        .small()
                        .outline()
                        .icon(shell::icon("upload").size(px(12.)))
                        .label("仅发布")
                        .disabled(ops.manual)
                        .tooltip(if ops.manual {
                            "人工验收保护中，已拦截真实发布"
                        } else {
                            "跳过构建，直接校验既有产物并上传发布"
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::DeployOnly, None, w, cx)
                        })),
                )
                .child(
                    Button::new("cicd-deploy")
                        .small()
                        .when(is_prod, |b| b.danger())
                        .when(!is_prod, |b| b.primary())
                        .icon(shell::icon("rocket").size(px(12.)))
                        .label(if is_prod {
                            "构建并发布（正式）"
                        } else {
                            "构建并发布"
                        })
                        .disabled(ops.manual)
                        .tooltip(if ops.manual {
                            "人工验收保护中，已拦截真实发布"
                        } else {
                            "预检 → 全构建闸门 → 制品校验 → 发布"
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::BuildAndDeploy, None, w, cx)
                        })),
                );
        }
        let mode_switch = shell::segmented_wrap(cx)
            .child(
                shell::segmented_item("cicd-mode-compose", !state.war_room, cx)
                    .child(shell::icon("layout-grid").size(px(11.)))
                    .child("编排")
                    .tooltip(|w, cx| {
                        Tooltip::new("编排态：展开仓库目标矩阵与完整命令参数").build(w, cx)
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops
                            && o.cicd.war_room
                        {
                            o.cicd.war_room = false;
                            o.cicd.summary_height = None;
                            cx.notify();
                        }
                    })),
            )
            .child(
                shell::segmented_item("cicd-mode-war", state.war_room, cx)
                    .child(shell::icon("activity").size(px(11.)))
                    .child("战情")
                    .tooltip(|w, cx| {
                        Tooltip::new("战情态：收缩目标栏并放大实时日志与阶段步进（⌘B）")
                            .build(w, cx)
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops
                            && !o.cicd.war_room
                        {
                            o.cicd.war_room = true;
                            o.cicd.summary_height = None;
                            cx.notify();
                        }
                    })),
            );
        let toolbar_left = h_flex()
            .id("cicd-toolbar-left")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_2()
            .items_center()
            .child(div().flex_shrink_0().child(tab_bar))
            .child(shell::divider_v(cx))
            .child(div().flex_shrink_0().child(env_pills))
            .child(shell::divider_v(cx))
            .child(div().flex_shrink_0().child(mode_switch))
            .child(shell::divider_v(cx))
            .child(tools_group);
        let action_bar = shell::toolbar(cx)
            .gap_2()
            .overflow_hidden()
            .child(toolbar_left)
            .child(right_actions);

        // 左/主区：编排态显示完整目标矩阵工具栏；战情态显示精简监控栏避免溢出裁切。
        let list_cfg_owner = cx.weak_entity();
        let list_header = if state.war_room {
            h_flex()
                .flex_shrink_0()
                .h(px(36.))
                .px_3()
                .gap_1p5()
                .items_center()
                .bg(cx.theme().muted.opacity(0.18))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    shell::icon("activity")
                        .size(px(13.))
                        .text_color(cx.theme().primary)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("战情监控"),
                )
                .child(shell::count_badge(state.config.targets.len(), cx))
                .child(div().flex_1().min_w_0())
                .child(
                    Button::new("cicd-war-back-compose")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("sliders-horizontal").size(px(11.)))
                        .label("编排")
                        .tooltip("切回编排态以调整勾选与源码来源")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.war_room = false;
                                o.cicd.summary_height = None;
                                cx.notify();
                            }
                        })),
                )
        } else {
            h_flex()
                .flex_shrink_0()
                .h(px(36.))
                .px_3()
                .gap_1p5()
                .items_center()
                .bg(cx.theme().muted.opacity(0.18))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!(
                            "目标矩阵 · {}/{}",
                            state.selected.len(),
                            state.config.targets.len()
                        )),
                )
                .child(
                    Button::new("cicd-sel-all")
                        .xsmall()
                        .ghost()
                        .label("全选")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.selected =
                                    o.cicd.config.targets.iter().map(|t| t.id.clone()).collect();
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("cicd-sel-none")
                        .xsmall()
                        .ghost()
                        .label("清空")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.selected.clear();
                                o.cicd.extras.clear();
                                cx.notify();
                            }
                        })),
                )
                .child(div().flex_1().min_w_0())
                .child(
                    div()
                        .id("cicd-policy-atomic-pill")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .tooltip(|w, cx| Tooltip::new("点击修改原子构建与脏分支策略").build(w, cx))
                        .on_click(cx.listener(|v, _, w, cx| {
                            if !v.ops.as_ref().is_some_and(|o| o.cicd.running) {
                                v.edit_cicd_resources(w, cx);
                            }
                        }))
                        .child(shell::badge(
                            if state.config.fail_fast {
                                "原子构建"
                            } else {
                                "独立构建"
                            },
                            if state.config.fail_fast {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                )
                .child(
                    div()
                        .id("cicd-policy-dirty-pill")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .tooltip(|w, cx| Tooltip::new("点击修改未提交变更默认策略").build(w, cx))
                        .on_click(cx.listener(|v, _, w, cx| {
                            if !v.ops.as_ref().is_some_and(|o| o.cicd.running) {
                                v.edit_cicd_resources(w, cx);
                            }
                        }))
                        .child(shell::badge(
                            format!("脏变更: {}", state.config.dirty_branch_policy.label()),
                            match state.config.dirty_branch_policy {
                                DirtyBranchPolicy::DiscardAndContinue => shell::Tone::Warning,
                                DirtyBranchPolicy::KeepAndBuild => shell::Tone::Primary,
                                DirtyBranchPolicy::Fail => shell::Tone::Neutral,
                            },
                            cx,
                        )),
                )
                .child(
                    div()
                        .id("cicd-pull-primary-tip")
                        .flex_shrink_0()
                        .tooltip(|w, cx| {
                            Tooltip::new("使用主检出分支构建前自动执行 fetch 与 ff-only 拉取（脏工作区或分叉时安全拦截）")
                                .build(w, cx)
                        })
                        .child(
                            Checkbox::new("cicd-pull-primary-default")
                                .label("构建前拉取")
                                .checked(state.config.pull_before_primary_build)
                                .disabled(busy)
                                .on_click(cx.listener(|v, val: &bool, _, cx| {
                                    let enabled = *val;
                                    if let Some(o) = &mut v.ops {
                                        o.cicd.config.pull_before_primary_build = enabled;
                                    }
                                    let msg = if enabled {
                                        "已开启主检出构建前自动拉取远程（ff-only）"
                                    } else {
                                        "已关闭主检出构建前自动拉取远程"
                                    };
                                    v.persist_cicd_config(msg, cx);
                                })),
                        ),
                )
                .child(
                    Button::new("cicd-src-primary")
                        .xsmall()
                        .ghost()
                        .label("全部主检出")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                for t in &o.cicd.config.targets {
                                    if let Some(ch) = o.cicd.choices.get(&t.repo_rel)
                                        && let Some(first) = ch.checkouts.first()
                                    {
                                        o.cicd.sources.insert(
                                            t.repo_rel.clone(),
                                            CicdSource::CurrentCheckout {
                                                path: first.path.clone(),
                                                label: first.label.clone(),
                                            },
                                        );
                                    }
                                }
                                cx.notify();
                            }
                        })),
                )
                .when(!ops.groups.is_empty(), |b| {
                    b.child(
                        Button::new("cicd-src-req")
                            .xsmall()
                            .ghost()
                            .label("对齐需求树")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(g) = o.groups.get(o.current)
                                {
                                    for (repo, root) in &g.board.roots {
                                        let rel = o
                                            .cicd
                                            .choices
                                            .iter()
                                            .find(|(k, ch)| {
                                                *k == repo
                                                    || ch.repo_root.file_name().and_then(|n| n.to_str())
                                                        == Some(repo.as_str())
                                            })
                                            .map(|(k, _)| k.clone())
                                            .unwrap_or_else(|| repo.clone());
                                        o.cicd.sources.insert(
                                            rel,
                                            CicdSource::CurrentCheckout {
                                                path: root.cwd.clone(),
                                                label: format!("需求树 · {}", root.binding.branch),
                                            },
                                        );
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(
                    Button::new("cicd-list-more")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("settings-2").size(px(11.)))
                        .label("配置")
                        .tooltip("提取部署配置或重新探测仓库清单")
                        .disabled(busy)
                        .dropdown_menu(move |menu, _, _| {
                            let (o1, o2) = (list_cfg_owner.clone(), list_cfg_owner.clone());
                            menu.item(
                                PopupMenuItem::new("提取部署配置（deploy/）")
                                    .icon(shell::menu_icon("download"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o1.update(cx, |v, cx| v.extract_deploy_config(cx));
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("重探清单")
                                    .icon(shell::menu_icon("refresh-cw"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o2.update(cx, |v, cx| v.rescan_cicd_targets(cx));
                                    }),
                            )
                        }),
                )
        };

        let mut target_list = v_flex()
            .id("cicd-targets-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();

        if state.config.targets.is_empty() {
            target_list = target_list.child(shell::empty(
                "package",
                "暂无仓库目标",
                "请先登记仓库，或点击「重探清单」自动生成默认打包配置。",
                cx,
            ));
        }

        let war_room = state.war_room;
        let run_cancelled = state.active_run.as_ref().is_some_and(|r| r.cancelled);
        let eff_stage_of = |s: TargetStage| effective_target_stage(s, state.running, run_cancelled);
        let total_targets = state.config.targets.len();
        for (idx, t) in state.config.targets.iter().enumerate() {
            let checked = state.selected.contains(&t.id);
            let extra_checked = state.extras.contains(&t.id);
            let live = state.live_targets.iter().find(|r| r.id == t.id);
            let source_label_full = state
                .sources
                .get(&t.repo_rel)
                .map(CicdSource::label)
                .unwrap_or_else(|| "未选择来源".into());
            let source_label_short = truncate_chars(&source_label_full, 28);
            let is_primary_selected = match state.sources.get(&t.repo_rel) {
                Some(CicdSource::CurrentCheckout { path, .. }) => state
                    .choices
                    .get(&t.repo_rel)
                    .and_then(|c| c.checkouts.iter().find(|co| co.is_primary))
                    .is_some_and(|co| path == &co.path),
                _ => false,
            };
            let show_pull_badge = is_primary_selected
                && t.should_pull_primary(state.config.pull_before_primary_build);
            let is_branch_src = matches!(
                state.sources.get(&t.repo_rel),
                Some(
                    CicdSource::LocalBranch { .. }
                        | CicdSource::DevBranchLatest { .. }
                        | CicdSource::SelectiveReleaseBranch { .. }
                )
            );
            let choices = state.choices.get(&t.repo_rel).cloned().unwrap_or_default();
            let owner = cx.weak_entity();
            let rel_for_menu = t.repo_rel.clone();
            let tid_chk = t.id.clone();
            let tid_ext = t.id.clone();
            let req_pri = t.extra_requires_primary;

            let src_btn = Button::new(("cicd-src-btn", idx))
                .xsmall()
                .outline()
                .disabled(busy)
                .tooltip(source_label_full.clone())
                .icon(
                    shell::icon(if is_branch_src {
                        "git-branch"
                    } else {
                        "folder-git-2"
                    })
                    .size(px(11.)),
                )
                .label(source_label_short)
                .dropdown_menu(move |mut menu, _, _| {
                    let o_rel = owner.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new("发布分支 / 挑提交（对比线上版本）…")
                                .icon(shell::icon("git-branch"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_rel.update(cx, |v, cx| {
                                        v.open_release_branch_dialog(idx, w, cx);
                                    });
                                }),
                        )
                        .separator()
                        .item(PopupMenuItem::new("── 当前本地检出 / 工作树 ──").disabled(true));
                    for co in &choices.checkouts {
                        let (o, rel, path, label) = (
                            owner.clone(),
                            rel_for_menu.clone(),
                            co.path.clone(),
                            co.label.clone(),
                        );
                        menu = menu.item(
                            PopupMenuItem::new(co.label.clone())
                                .icon(shell::icon("folder-git-2"))
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.sources.insert(
                                                rel.clone(),
                                                CicdSource::CurrentCheckout {
                                                    path: path.clone(),
                                                    label: label.clone(),
                                                },
                                            );
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    if !choices.branches.is_empty() {
                        menu = menu.separator().item(
                            PopupMenuItem::new("── 选取本地分支（隔离构建） ──").disabled(true),
                        );
                        for br in &choices.branches {
                            let (o, rel, bname) = (owner.clone(), rel_for_menu.clone(), br.clone());
                            menu = menu.item(
                                PopupMenuItem::new(br.clone())
                                    .icon(shell::icon("git-branch"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            if let Some(ops) = &mut v.ops {
                                                ops.cicd.sources.insert(
                                                    rel.clone(),
                                                    CicdSource::LocalBranch {
                                                        branch: bname.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                    }
                    menu.scrollable(true).max_h(px(360.))
                });

            let cmd_preview = if t.build_cmd.is_empty() {
                "未配置构建命令".into()
            } else {
                t.build_cmd.join(" ")
            };
            let art_preview = if t.artifact_path.is_empty() {
                "未配置产物路径".into()
            } else {
                t.artifact_path.clone()
            };

            let cmd_line_full = format!("{cmd_preview} → {art_preview}");
            let cmd_line_tip = cmd_line_full.clone();
            let is_failed = live.is_some_and(|r| r.stage == TargetStage::Failed);
            let fail_jump = if is_failed {
                live.and_then(|r| {
                    r.error
                        .as_ref()
                        .map(|err| (err.clone(), failed_log_stage_for(r)))
                })
            } else {
                None
            };
            let eff_dep_stage = effective_deploy_stage(t);
            let dep_count = t.deploy_depends_on.len() + t.build_depends_on.len();
            let dep_tip = if dep_count > 0 {
                let mut parts = Vec::new();
                if !t.deploy_depends_on.is_empty() {
                    parts.push(format!("发布依赖: {}", t.deploy_depends_on.join(", ")));
                }
                if !t.build_depends_on.is_empty() {
                    parts.push(format!("构建依赖: {}", t.build_depends_on.join(", ")));
                }
                parts.join(" · ")
            } else {
                String::new()
            };

            let row_top = h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_center()
                .child(
                    Checkbox::new(("cicd-chk", idx))
                        .checked(checked)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, val: &bool, _, cx| {
                            if let Some(o) = &mut v.ops {
                                if *val {
                                    o.cicd.selected.insert(tid_chk.clone());
                                } else {
                                    o.cicd.selected.remove(&tid_chk);
                                    o.cicd.extras.remove(&tid_chk);
                                }
                                cx.notify();
                            }
                        })),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t.label.clone()),
                )
                .when(eff_dep_stage != DeployStage::Auto, |h| {
                    h.child(div().flex_shrink_0().child(shell::badge(
                        eff_dep_stage.short_label(),
                        match eff_dep_stage {
                            DeployStage::Infra => shell::Tone::Warning,
                            DeployStage::Backend => shell::Tone::Primary,
                            DeployStage::Frontend => shell::Tone::Neutral,
                            DeployStage::Post => shell::Tone::Success,
                            DeployStage::Auto => shell::Tone::Neutral,
                        },
                        cx,
                    )))
                })
                .when(dep_count > 0, |h| {
                    let tip = dep_tip.clone();
                    h.child(
                        div()
                            .id(("cicd-dep-badge", idx))
                            .flex_shrink_0()
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .child(shell::badge(
                                format!("依赖 {dep_count}"),
                                shell::Tone::Neutral,
                                cx,
                            )),
                    )
                })
                .when_some(live, |h, rec| {
                    let st = eff_stage_of(rec.stage);
                    h.child(div().flex_shrink_0().child(shell::badge(
                        st.label(),
                        stage_tone(st),
                        cx,
                    )))
                })
                .when_some(live.filter(|r| r.dirty), |h, _| {
                    h.child(div().flex_shrink_0().child(shell::badge(
                        "含未提交改动",
                        shell::Tone::Warning,
                        cx,
                    )))
                })
                .when_some(live.filter(|r| r.cache_hit), |h, _| {
                    h.child(div().flex_shrink_0().child(shell::badge(
                        "缓存命中",
                        shell::Tone::Success,
                        cx,
                    )))
                })
                .when_some(live.and_then(|r| r.cd_exit_code), |h, code| {
                    h.child(div().flex_shrink_0().child(shell::badge(
                        format!("CD: {code}"),
                        if code == 0 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    )))
                })
                .child(div().flex_1().min_w_0())
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_2()
                        .items_center()
                        .when_some(live.and_then(|r| r.artifact_bytes), |h, sz| {
                            h.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format_bytes(sz)),
                            )
                        })
                        .when_some(t.extra_label.as_ref(), |h, elabel| {
                            let elabel = elabel.clone();
                            h.child(
                                Checkbox::new(("cicd-ext", idx))
                                    .label(elabel)
                                    .checked(extra_checked)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                        if let Some(o) = &mut v.ops {
                                            if *val {
                                                o.cicd.extras.insert(tid_ext.clone());
                                                if req_pri {
                                                    o.cicd.selected.insert(tid_ext.clone());
                                                }
                                            } else {
                                                o.cicd.extras.remove(&tid_ext);
                                            }
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(
                            Button::new(("cicd-cfg", idx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("wrench").size(px(12.)))
                                .tooltip("编辑此仓库的构建命令、产物路径与发布目标")
                                .disabled(busy)
                                .on_click(
                                    cx.listener(move |v, _, w, cx| v.edit_cicd_target(idx, w, cx)),
                                ),
                        ),
                );

            let is_running_row = state.running
                && live.is_some_and(|r| {
                    matches!(
                        eff_stage_of(r.stage),
                        TargetStage::Preflight
                            | TargetStage::Building
                            | TargetStage::Verifying
                            | TargetStage::Uploading
                            | TargetStage::Uploaded
                            | TargetStage::Deploying
                    )
                });
            let is_passed_row = live.is_some_and(|r| eff_stage_of(r.stage) == TargetStage::Passed);
            let is_skipped_row =
                live.is_some_and(|r| eff_stage_of(r.stage) == TargetStage::Skipped);
            let strip_color = if is_failed {
                cx.theme().danger
            } else if is_running_row {
                cx.theme().primary
            } else if is_passed_row {
                cx.theme().success
            } else if is_skipped_row {
                cx.theme().warning
            } else {
                transparent_black()
            };
            let fail_pres = shell::presence(
                SharedString::from(format!("cicd-fail-pres-{idx}")),
                is_failed && !war_room,
                160,
                window,
                cx,
            );
            let cmd_hover_full = cmd_line_full.clone();
            let cmd_hover_src = source_label_full.clone();
            let cmd_hover_pull = show_pull_badge;

            let row_sub_el = HoverCard::new(("cicd-cmd-hc", idx))
                .anchor(Anchor::BottomLeft)
                .open_delay(Duration::from_millis(280))
                .close_delay(Duration::from_millis(120))
                .trigger(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(cmd_line_full),
                )
                .content(move |_, _, cx| {
                    let th = cx.theme();
                    v_flex()
                        .w(px(380.))
                        .p_2p5()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("构建与产物预览"),
                                )
                                .when(cmd_hover_pull, |r| {
                                    r.child(shell::badge("构建前拉取", shell::Tone::Primary, cx))
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(th.muted_foreground)
                                .child(format!("来源：{}", cmd_hover_src)),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded(px(6.))
                                .bg(th.muted.opacity(0.32))
                                .font_family(th.mono_font_family.clone())
                                .text_xs()
                                .line_height(px(16.))
                                .whitespace_normal()
                                .child(cmd_hover_full.clone()),
                        )
                });

            let target_log_active = matches!(
                &state.log_tab,
                LogViewTab::Repo(id) if id == &t.id
            );
            let war_jump_id = if war_room {
                live.filter(|r| target_has_any_log(r)).map(|r| r.id.clone())
            } else {
                None
            };
            let mut row = v_flex()
                .relative()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .pl(px(14.))
                .pr_3()
                .py(if war_room { px(6.) } else { px(8.) })
                .gap_1p5()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .when(war_room && target_log_active, |r| {
                    r.bg(cx.theme().primary.opacity(0.09))
                })
                .when(is_failed && !(war_room && target_log_active), |r| {
                    r.bg(cx.theme().danger.opacity(0.05))
                })
                .when(!war_room && !is_failed && checked, |r| {
                    r.bg(cx.theme().primary.opacity(0.025))
                })
                .hover(|s| s.bg(cx.theme().list_hover.opacity(0.55)))
                .child(div().absolute().left_0().top_0().bottom_0().w(px(3.)).bg(
                    if war_room && target_log_active {
                        cx.theme().primary
                    } else {
                        strip_color
                    },
                ))
                .child(if war_room {
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .when(is_running_row, |h| {
                            h.child(shell::pulse_dot(
                                ("cicd-war-row-dot", idx),
                                cx.theme().primary,
                            ))
                        })
                        .when(!is_running_row, |h| {
                            h.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(
                                if is_failed {
                                    cx.theme().danger
                                } else if is_passed_row {
                                    cx.theme().success
                                } else if is_skipped_row {
                                    cx.theme().warning
                                } else {
                                    cx.theme().muted_foreground.opacity(0.35)
                                },
                            ))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(t.label.clone()),
                        )
                        .when_some(live, |h, rec| {
                            let st = eff_stage_of(rec.stage);
                            h.child(shell::badge(st.label(), stage_tone(st), cx))
                        })
                        .when_some(live.and_then(|r| r.artifact_bytes), |h, sz| {
                            h.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format_bytes(sz)),
                            )
                        })
                } else {
                    row_top.when(is_running_row, |h| {
                        h.child(shell::pulse_dot(("cicd-run-dot", idx), cx.theme().primary))
                    })
                });

            if !war_room {
                let row_sub = h_flex()
                    .w_full()
                    .min_w_0()
                    .pl(px(24.))
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .max_w(px(240.))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child(src_btn),
                    )
                    .when(show_pull_badge, |h| {
                        h.child(div().flex_shrink_0().child(shell::badge(
                            "构建前拉取",
                            shell::Tone::Primary,
                            cx,
                        )))
                    })
                    .child(row_sub_el);
                let _ = cmd_line_tip;
                row = row.child(row_sub);
            } else {
                let _ = cmd_line_tip;
                let _ = src_btn;
                let _ = row_top;
            }

            if fail_pres.should_render()
                && let Some((err_text, fail_stage_opt)) = fail_jump
            {
                let err_tip = err_text.clone();
                let fail_tid = t.id.clone();
                let fail_stage = fail_stage_opt.map(|(st, _)| st);
                let has_fail_stage = fail_stage.is_some();
                let fail_el = h_flex()
                    .id(("cicd-row-err", idx))
                    .w_full()
                    .min_w_0()
                    .pl(px(24.))
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .when(has_fail_stage, |el| {
                        let tid = fail_tid.clone();
                        el.cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.open_repo_log_tab(&tid, fail_stage);
                                    cx.notify();
                                }
                            }))
                    })
                    .tooltip(move |w, cx| Tooltip::new(err_tip.clone()).build(w, cx))
                    .child(shell::icon("circle-alert").size(px(12.)).flex_shrink_0())
                    .child(div().flex_1().min_w_0().truncate().child(err_text))
                    .when(has_fail_stage, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .font_weight(FontWeight::MEDIUM)
                                .child("查看日志 →"),
                        )
                    })
                    .into_any_element();
                row = row.child(shell::motion_reveal(
                    ("cicd-fail-rev", idx),
                    fail_pres.progress,
                    fail_el,
                ));
            }
            let row_el: AnyElement = if war_room {
                div()
                    .id(("cicd-war-row", idx))
                    .w_full()
                    .cursor_pointer()
                    .tooltip(|w, cx| Tooltip::new("点击切换右侧日志到该目标").build(w, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            if let Some(ref tid) = war_jump_id {
                                o.cicd.open_repo_log_tab(tid, None);
                            } else {
                                o.cicd.log_tab = LogViewTab::Summary;
                                o.cicd.tab_log_lines.clear();
                                o.cicd.log_follow = true;
                                o.cicd.log_just_jumped = true;
                                o.cicd.log_scroll.scroll_to_bottom();
                            }
                            cx.notify();
                        }
                    }))
                    .child(row)
                    .into_any_element()
            } else {
                row.into_any_element()
            };
            target_list = target_list.child(shell::stagger_enter(
                SharedString::from(format!("cicd-row-stagger-{}-{idx}", state.active_env)),
                idx,
                total_targets,
                div().w_full().child(row_el),
            ));
        }

        // 左侧目标矩阵不带 `.flex_1()`，避免 `flex_basis: 0%` 吞掉显式宽度动画。
        let left_pane = v_flex()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .bg(shell::pane_bg(cx))
            .child(list_header)
            .child(target_list);

        // 右区：5 阶段流光连接步进轨 + 实时日志 + 右侧滑出历史抽屉
        let stage_rank = |s: TargetStage| -> u8 {
            match s {
                TargetStage::Pending | TargetStage::Skipped | TargetStage::Cancelled => 0,
                TargetStage::Preflight => 1,
                TargetStage::Building => 2,
                TargetStage::Verifying => 3,
                TargetStage::Uploading | TargetStage::Uploaded => 4,
                TargetStage::Deploying => 5,
                TargetStage::Passed => 6,
                TargetStage::Failed => 9,
            }
        };
        let eff_max_rank = state
            .live_targets
            .iter()
            .map(|t| stage_rank(eff_stage_of(t.stage)))
            .filter(|&r| r != 9)
            .max()
            .unwrap_or(0);
        let any_failed = state
            .live_targets
            .iter()
            .any(|t| t.stage == TargetStage::Failed);
        let fail_rank = state
            .live_targets
            .iter()
            .filter(|t| t.stage == TargetStage::Failed)
            .map(failed_stage_rank)
            .max()
            .unwrap_or(1);
        let completed_frontier = if any_failed { fail_rank } else { eff_max_rank };
        let all_passed = !state.live_targets.is_empty()
            && !state.running
            && !any_failed
            && state.live_targets.iter().all(|t| {
                matches!(
                    eff_stage_of(t.stage),
                    TargetStage::Passed | TargetStage::Skipped
                )
            })
            && state
                .live_targets
                .iter()
                .any(|t| eff_stage_of(t.stage) == TargetStage::Passed);
        let steps: &[(usize, TargetStage, &'static str)] = &[
            (1, TargetStage::Preflight, "1 预检"),
            (2, TargetStage::Building, "2 构建"),
            (3, TargetStage::Verifying, "3 校验"),
            (4, TargetStage::Uploading, "4 上传"),
            (5, TargetStage::Deploying, "5 发布"),
        ];
        let mut progress_bar = h_flex()
            .flex_shrink_0()
            .h(px(36.))
            .px_3()
            .gap_1()
            .items_center()
            .bg(cx.theme().muted.opacity(0.18))
            .border_b_1()
            .border_color(cx.theme().border);
        let t_prog = cx.theme();
        for (si, (rank, stage_enum, label)) in steps.iter().enumerate() {
            let is_active = state.running
                && state.live_targets.iter().any(|t| {
                    t.stage == *stage_enum
                        || (*stage_enum == TargetStage::Uploading
                            && t.stage == TargetStage::Uploaded
                            && !state
                                .live_targets
                                .iter()
                                .any(|x| x.stage == TargetStage::Deploying))
                });
            let is_fail_here = any_failed && !is_active && (*rank as u8 == fail_rank);
            let is_done =
                all_passed || (!is_active && !is_fail_here && (*rank as u8) < completed_frontier);
            if si > 0 {
                progress_bar = progress_bar.child(
                    div()
                        .w(px(12.))
                        .h(px(1.5))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(if is_done || is_active {
                            t_prog.success.opacity(0.75)
                        } else if is_fail_here {
                            t_prog.danger.opacity(0.7)
                        } else {
                            t_prog.border
                        }),
                );
            }
            let pill = h_flex()
                .flex_shrink_0()
                .h(px(21.))
                .px_2()
                .gap_1()
                .items_center()
                .rounded_full()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .when(is_active, |p| {
                    p.bg(t_prog.primary.opacity(0.14))
                        .text_color(t_prog.primary)
                        .child(
                            ProgressCircle::new(("cicd-stage-prog", *rank))
                                .small()
                                .color(t_prog.primary)
                                .loading(true),
                        )
                        .child(ShimmerText::new(*label))
                })
                .when(is_done, |p| {
                    p.bg(t_prog.success.opacity(0.12))
                        .text_color(t_prog.success)
                        .child(shell::icon("circle-check").size(px(11.)))
                        .child(*label)
                })
                .when(is_fail_here, |p| {
                    p.bg(t_prog.danger.opacity(0.13))
                        .text_color(t_prog.danger)
                        .child(shell::icon("circle-alert").size(px(11.)))
                        .child(*label)
                })
                .when(!is_active && !is_done && !is_fail_here, |p| {
                    p.bg(t_prog.muted.opacity(0.75))
                        .text_color(t_prog.muted_foreground)
                        .child(*label)
                });
            progress_bar = progress_bar.child(pill);
        }
        let progress_bar = progress_bar
            .child(div().flex_1())
            .when(busy, |bar| {
                bar.child(
                    Button::new("cicd-step-stop")
                        .xsmall()
                        .danger()
                        .icon(shell::icon("square").size(px(10.)))
                        .label(if state.cancelling {
                            "正在中止…"
                        } else {
                            "立即中止"
                        })
                        .disabled(state.cancelling)
                        .tooltip("强制终止所有在途构建与传输进程组")
                        .on_click(cx.listener(|v, _, _, cx| v.abort_cicd_run(cx))),
                )
            })
            .when(!busy && has_clearable_status, |bar| {
                bar.child(
                    Button::new("cicd-step-clear")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("eraser").size(px(12.)))
                        .label("清除状态")
                        .tooltip("清除当前面板上保留的上次运行状态（历史记录仍保留）")
                        .on_click(cx.listener(|v, _, _, cx| v.clear_cicd_status(cx))),
                )
            })
            .child(
                Button::new("cicd-toggle-hist")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("clock").size(px(12.)))
                    .label(format!("历史 ({})", state.runs.len()))
                    .tooltip("展开右侧运行历史抽屉")
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(WorkspaceEvent::OpenRightDrawer(
                            spatial::DrawerKind::CicdHistory,
                        ));
                    })),
            );

        let shown_logs = if state.log_tab == LogViewTab::Summary {
            &state.live_logs
        } else {
            &state.tab_log_lines
        };
        let copy_logs = shown_logs.join("\n");
        let default_sum_h = if state.war_room { 152.0 } else { 196.0 };
        let summary_h = state
            .summary_height
            .unwrap_or(default_sum_h)
            .clamp(64.0, 520.0);
        let has_summary_split = !state.live_targets.is_empty() && !state.log_maximized;
        let log_bar = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .child(
                div().text_xs().font_weight(FontWeight::MEDIUM).child(
                    state
                        .active_run
                        .as_ref()
                        .map(|r| {
                            format!(
                                "{} · {} · {}",
                                r.started_at,
                                r.env_name,
                                if r.passed {
                                    "通过"
                                } else if r.cancelled {
                                    "已中止"
                                } else {
                                    "存在失败"
                                }
                            )
                        })
                        .unwrap_or_else(|| "执行日志".into()),
                ),
            )
            .child(div().flex_1())
            .child(
                Button::new("cicd-log-follow")
                    .xsmall()
                    .when(state.log_follow, |b| b.outline())
                    .when(!state.log_follow, |b| b.ghost())
                    .label(if state.log_follow {
                        "跟随中"
                    } else {
                        "自动滚底"
                    })
                    .tooltip("切换日志自动跟随最新行（向上滚动会自动暂停）")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.log_follow = !o.cicd.log_follow;
                            if o.cicd.log_follow {
                                o.cicd.log_just_jumped = true;
                                o.cicd.log_scroll.scroll_to_bottom();
                            }
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("cicd-log-bottom")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("arrow-down").size(px(12.)))
                    .label("最新")
                    .tooltip("跳转到最新一行并恢复自动跟随")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            if let Some((active_id, active_stage, path)) =
                                o.cicd.resolved_active_log_source()
                            {
                                let _ = active_id;
                                if let Ok(lines) = read_log_tail_lines(Path::new(&path), 1500) {
                                    o.cicd.tab_log_lines = lines;
                                } else {
                                    o.cicd.tab_log_lines =
                                        vec![format!("读取{}日志失败", active_stage.label())];
                                }
                            }
                            o.cicd.log_follow = true;
                            o.cicd.log_just_jumped = true;
                            o.cicd.log_scroll.scroll_to_bottom();
                            cx.notify();
                        }
                    })),
            )
            .when(has_summary_split, |bar| {
                bar.child(
                    Button::new("cicd-log-taller")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-up").size(px(12.)))
                        .tooltip("增高日志窗口")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                let cur = o
                                    .cicd
                                    .summary_height
                                    .unwrap_or(default_sum_h)
                                    .clamp(64.0, 520.0);
                                o.cicd.summary_height = Some((cur - 64.0).max(64.0));
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("cicd-log-shorter")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-down").size(px(12.)))
                        .tooltip("降低日志窗口")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                let cur = o
                                    .cicd
                                    .summary_height
                                    .unwrap_or(default_sum_h)
                                    .clamp(64.0, 520.0);
                                o.cicd.summary_height = Some((cur + 64.0).min(520.0));
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                Button::new("cicd-max-log")
                    .xsmall()
                    .ghost()
                    .icon(
                        shell::icon(if state.log_maximized {
                            "minimize-2"
                        } else {
                            "maximize-2"
                        })
                        .size(px(12.)),
                    )
                    .tooltip(if state.log_maximized {
                        "还原摘要与日志分栏"
                    } else {
                        "最大化日志窗口"
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.log_maximized = !o.cicd.log_maximized;
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("cicd-copy-log")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy").size(px(12.)))
                    .tooltip("复制完整输出")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_logs.clone()));
                    }),
            )
            .child(
                Button::new("cicd-clear-log")
                    .xsmall()
                    .ghost()
                    .label("清空")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            if o.cicd.log_tab == LogViewTab::Summary {
                                o.cicd.live_logs.clear();
                            } else {
                                o.cicd.tab_log_lines.clear();
                            }
                            cx.notify();
                        }
                    })),
            );

        let right_pane = shell::pane(cx).child(progress_bar);

        // 编排态显示逐目标详情列表；战情态显示 KPI 指标条与多列实时态势卡片网格。
        let summary_panel: Option<AnyElement> = if !state.live_targets.is_empty() {
            if state.war_room {
                let total_cnt = state.live_targets.len();
                let passed_cnt = state
                    .live_targets
                    .iter()
                    .filter(|r| eff_stage_of(r.stage) == TargetStage::Passed)
                    .count();
                let running_cnt = if state.running {
                    state
                        .live_targets
                        .iter()
                        .filter(|r| {
                            matches!(
                                eff_stage_of(r.stage),
                                TargetStage::Preflight
                                    | TargetStage::Building
                                    | TargetStage::Verifying
                                    | TargetStage::Uploading
                                    | TargetStage::Uploaded
                                    | TargetStage::Deploying
                            )
                        })
                        .count()
                } else {
                    0
                };
                let failed_cnt = state
                    .live_targets
                    .iter()
                    .filter(|r| eff_stage_of(r.stage) == TargetStage::Failed)
                    .count();
                let skipped_cnt = state
                    .live_targets
                    .iter()
                    .filter(|r| eff_stage_of(r.stage) == TargetStage::Skipped)
                    .count();
                let cancelled_cnt = state
                    .live_targets
                    .iter()
                    .filter(|r| eff_stage_of(r.stage) == TargetStage::Cancelled)
                    .count();
                let first_fail_jump = state
                    .live_targets
                    .iter()
                    .find(|r| r.stage == TargetStage::Failed)
                    .and_then(|r| failed_log_stage_for(r).map(|(stage, _)| (r.id.clone(), stage)));
                let kpi_bar = h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(shell::badge(
                        format!("总目标 {total_cnt}"),
                        shell::Tone::Neutral,
                        cx,
                    ))
                    .child(shell::badge(
                        format!("通过 {passed_cnt}"),
                        shell::Tone::Success,
                        cx,
                    ))
                    .child(shell::badge(
                        format!("执行中 {running_cnt}"),
                        shell::Tone::Primary,
                        cx,
                    ))
                    .child(if let Some((fail_id, fail_stage)) = first_fail_jump {
                        div()
                            .id("cicd-war-kpi-fail")
                            .cursor_pointer()
                            .tooltip(|w, cx| Tooltip::new("点击定位首个失败目标日志").build(w, cx))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.open_repo_log_tab(&fail_id, Some(fail_stage));
                                    cx.notify();
                                }
                            }))
                            .child(shell::badge(
                                format!("失败 {failed_cnt} →"),
                                shell::Tone::Danger,
                                cx,
                            ))
                            .into_any_element()
                    } else {
                        shell::badge(format!("失败 {failed_cnt}"), shell::Tone::Danger, cx)
                            .into_any_element()
                    })
                    .child(shell::badge(
                        format!("已跳过 {skipped_cnt}"),
                        shell::Tone::Warning,
                        cx,
                    ))
                    .when(cancelled_cnt > 0, |bar| {
                        bar.child(shell::badge(
                            format!("已中止 {cancelled_cnt}"),
                            shell::Tone::Warning,
                            cx,
                        ))
                    });
                let mut cards = h_flex().w_full().flex_wrap().gap_2().items_stretch();
                for (sidx, rec) in state.live_targets.iter().enumerate() {
                    let short_oid = if rec.commit_oid.len() >= 8 {
                        &rec.commit_oid[..8]
                    } else {
                        &rec.commit_oid
                    };
                    let eff_stage = eff_stage_of(rec.stage);
                    let is_fail = eff_stage == TargetStage::Failed;
                    let is_skip = eff_stage == TargetStage::Skipped;
                    let is_active = state.running
                        && matches!(
                            eff_stage,
                            TargetStage::Preflight
                                | TargetStage::Building
                                | TargetStage::Verifying
                                | TargetStage::Uploading
                                | TargetStage::Uploaded
                                | TargetStage::Deploying
                        );
                    let can_jump = target_has_any_log(rec);
                    let jump_id = rec.id.clone();
                    let card_active = matches!(
                        &state.log_tab,
                        LogViewTab::Repo(id) if id == &rec.id
                    );
                    let card = v_flex()
                        .id(("cicd-war-card", sidx))
                        .flex_grow_1()
                        .min_w(px(200.))
                        .max_w(px(320.))
                        .p_2()
                        .gap_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if card_active {
                            cx.theme().primary.opacity(0.65)
                        } else if is_fail {
                            cx.theme().danger.opacity(0.42)
                        } else {
                            cx.theme().border.opacity(0.75)
                        })
                        .bg(if card_active {
                            cx.theme().primary.opacity(0.06)
                        } else if is_fail {
                            cx.theme().danger.opacity(0.06)
                        } else {
                            cx.theme().muted.opacity(0.18)
                        })
                        .when(can_jump, |c| {
                            let jid = jump_id.clone();
                            c.cursor_pointer()
                                .hover(|s| s.border_color(cx.theme().primary.opacity(0.55)))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(o) = &mut v.ops {
                                        o.cicd.open_repo_log_tab(&jid, None);
                                        cx.notify();
                                    }
                                }))
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .when(is_active, |row| {
                                    row.child(shell::pulse_dot(
                                        ("cicd-war-card-dot", sidx),
                                        cx.theme().primary,
                                    ))
                                })
                                .child(shell::badge(eff_stage.label(), stage_tone(eff_stage), cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(rec.label.clone()),
                                ),
                        )
                        .when(!rec.branch.is_empty(), |c| {
                            c.child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(cx.theme().muted_foreground)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(format!("{} {short_oid}", rec.branch)),
                            )
                        })
                        .when_some(rec.error.as_ref(), |c, err| {
                            c.child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(if is_fail {
                                        cx.theme().danger
                                    } else if is_skip {
                                        cx.theme().muted_foreground
                                    } else {
                                        cx.theme().warning
                                    })
                                    .child(err.clone()),
                            )
                        })
                        .when(can_jump || rec.artifact_bytes.is_some(), |c| {
                            c.child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .when_some(rec.artifact_bytes, |row, bytes| {
                                        row.child(
                                            div()
                                                .text_size(px(10.5))
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format_bytes(bytes)),
                                        )
                                    })
                                    .child(div().flex_1())
                                    .when(can_jump, |row| {
                                        row.child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(cx.theme().primary)
                                                .child("看日志 →"),
                                        )
                                    }),
                            )
                        });
                    cards = cards.child(card);
                }
                Some(
                    v_flex()
                        .id("cicd-war-telemetry")
                        .w_full()
                        .h(px(summary_h))
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .child(kpi_bar)
                        .child(cards)
                        .into_any_element(),
                )
            } else {
                let mut sum = v_flex()
                    .id("cicd-target-summary")
                    .w_full()
                    .h(px(summary_h))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .px_3()
                    .py_1p5()
                    .gap_1p5();
                for (sidx, rec) in state.live_targets.iter().enumerate() {
                    let short_oid = if rec.commit_oid.len() >= 8 {
                        &rec.commit_oid[..8]
                    } else {
                        &rec.commit_oid
                    };
                    let eff_stage = eff_stage_of(rec.stage);
                    let is_fail = eff_stage == TargetStage::Failed;
                    let is_skip = eff_stage == TargetStage::Skipped;
                    let fail_stage_opt = is_fail.then(|| failed_log_stage_for(rec)).flatten();
                    let fail_tid = rec.id.clone();
                    let header = h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(div().flex_shrink_0().child(shell::badge(
                            eff_stage.label(),
                            stage_tone(eff_stage),
                            cx,
                        )))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(rec.label.clone()),
                        )
                        .when(!rec.branch.is_empty(), |r| {
                            r.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(cx.theme().muted_foreground)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(format!("{} {short_oid}", rec.branch)),
                            )
                        })
                        .child(div().flex_1())
                        .when_some(fail_stage_opt, |r, (stage, _)| {
                            let tid = fail_tid.clone();
                            r.child(
                                Button::new(("cicd-sum-log", sidx))
                                    .xsmall()
                                    .ghost()
                                    .label("查看日志")
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(o) = &mut v.ops {
                                            o.cicd.open_repo_log_tab(&tid, Some(stage));
                                            cx.notify();
                                        }
                                    })),
                            )
                        });
                    let card = v_flex()
                        .w_full()
                        .gap(px(3.))
                        .when(is_fail, |c| {
                            c.rounded_md()
                                .border_1()
                                .border_color(cx.theme().danger.opacity(0.35))
                                .bg(cx.theme().danger.opacity(0.06))
                                .px_2p5()
                                .py_1p5()
                        })
                        .child(header)
                        .when_some(rec.error.as_ref(), |v, err| {
                            v.child(
                                div()
                                    .w_full()
                                    .text_xs()
                                    .line_height(px(17.))
                                    .whitespace_normal()
                                    .text_color(if is_fail {
                                        cx.theme().danger
                                    } else if is_skip {
                                        cx.theme().muted_foreground
                                    } else {
                                        cx.theme().warning
                                    })
                                    .child(err.clone()),
                            )
                        });
                    sum = sum.child(card);
                }
                Some(sum.into_any_element())
            }
        } else {
            None
        };

        let t_log = cx.theme();
        let summary_active = state.log_tab == LogViewTab::Summary;
        let mut log_tabs = h_flex()
            .id("cicd-log-tabs")
            .h(px(36.))
            .flex_shrink_0()
            .px_2p5()
            .gap(px(5.))
            .items_center()
            .overflow_x_scroll()
            .bg(t_log.muted.opacity(0.24))
            .border_b_1()
            .border_color(t_log.border.opacity(0.6))
            .child(
                h_flex()
                    .id("cicd-log-tab-summary")
                    .flex_shrink_0()
                    .h(px(26.))
                    .px_2p5()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if summary_active {
                        t_log.border.opacity(0.88)
                    } else {
                        transparent_black()
                    })
                    .bg(if summary_active {
                        t_log.popover
                    } else {
                        transparent_black()
                    })
                    .when(summary_active, |el| el.shadow_xs())
                    .cursor_pointer()
                    .hover(|s| {
                        if summary_active {
                            s
                        } else {
                            s.bg(t_log.list_hover)
                        }
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.log_tab = LogViewTab::Summary;
                            o.cicd.tab_log_lines.clear();
                            o.cicd.log_follow = true;
                            o.cicd.log_just_jumped = true;
                            o.cicd.log_scroll.scroll_to_bottom();
                            cx.notify();
                        }
                    }))
                    .child(
                        shell::icon("terminal")
                            .size(px(12.))
                            .flex_shrink_0()
                            .text_color(if summary_active {
                                t_log.primary
                            } else {
                                t_log.muted_foreground
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(if summary_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if summary_active {
                                t_log.foreground
                            } else {
                                t_log.muted_foreground
                            })
                            .child("总日志"),
                    ),
            );

        let closed_log_items: Vec<(String, String)> = state
            .live_targets
            .iter()
            .filter(|r| target_has_any_log(r) && !state.open_log_repos.iter().any(|x| x == &r.id))
            .map(|r| (r.id.clone(), r.label.clone()))
            .collect();
        let owner_tabs = cx.weak_entity();
        for (tidx, open_id) in state.open_log_repos.iter().enumerate() {
            let Some(rec) = state.live_targets.iter().find(|r| &r.id == open_id) else {
                continue;
            };
            let tab_active = matches!(&state.log_tab, LogViewTab::Repo(id) if id == open_id);
            let pinned_stage = state.repo_log_stages.get(open_id).copied().flatten();
            let resolved_stage = resolve_repo_log_stage(rec, pinned_stage);
            let latest_auto_stage = resolve_repo_log_stage(rec, None).map(|(st, _)| st);
            let current_stage = resolved_stage
                .as_ref()
                .map(|(st, _)| *st)
                .unwrap_or(RepoLogStage::Build);
            let eff_stage = eff_stage_of(rec.stage);
            let is_fail = eff_stage == TargetStage::Failed;
            let is_passed = eff_stage == TargetStage::Passed;
            let is_skip = matches!(eff_stage, TargetStage::Skipped | TargetStage::Cancelled);
            let is_live_dot = state.running
                && matches!(
                    eff_stage,
                    TargetStage::Preflight
                        | TargetStage::Building
                        | TargetStage::Verifying
                        | TargetStage::Uploading
                        | TargetStage::Uploaded
                        | TargetStage::Deploying
                );
            let dot_color = if is_fail {
                t_log.danger
            } else if is_passed {
                t_log.success
            } else if is_skip {
                t_log.warning
            } else if is_live_dot {
                t_log.primary
            } else {
                t_log.muted_foreground.opacity(0.55)
            };
            let failed_stage_only = is_fail
                .then(|| failed_log_stage_for(rec).map(|(s, _)| s))
                .flatten();
            let stage_avail = [
                (RepoLogStage::Build, rec.build_log_path.is_some()),
                (RepoLogStage::Upload, rec.upload_log_path.is_some()),
                (RepoLogStage::Cd, rec.cd_log_path.is_some()),
            ];
            let tid_select = open_id.clone();
            let tid_mid = open_id.clone();
            let tid_close = open_id.clone();
            let tid_menu = open_id.clone();
            let owner_menu = owner_tabs.clone();
            let tlabel = rec.label.clone();
            let tlabel_tip = format!(
                "{} · 当前阶段：{}{}（中键或点击 × 关闭标签）",
                rec.label,
                current_stage.label(),
                if pinned_stage.is_none() {
                    "（自动最新）"
                } else {
                    "（已锁定）"
                }
            );
            let stage_btn_label = format!("{} ▾", current_stage.label());
            let stage_btn = div()
                .id(("cicd-log-stage-wrap", tidx))
                .flex_shrink_0()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(("cicd-log-stage-dd", tidx))
                        .xsmall()
                        .ghost()
                        .label(stage_btn_label)
                        .tooltip("切换该仓库的日志阶段（默认跟随最新阶段）")
                        .dropdown_menu(move |mut menu, _, _| {
                            let auto_label = match latest_auto_stage {
                                Some(st) => format!("最新阶段（自动 · {}）", st.label()),
                                None => "最新阶段（自动）".into(),
                            };
                            let o_auto = owner_menu.clone();
                            let t_auto = tid_menu.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new(if pinned_stage.is_none() {
                                        format!("✓ {auto_label}")
                                    } else {
                                        auto_label
                                    })
                                    .icon(shell::menu_icon("sparkles"))
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = o_auto.update(cx, |v, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.set_repo_log_stage(&t_auto, None);
                                                    cx.notify();
                                                }
                                            });
                                        },
                                    ),
                                )
                                .separator();
                            for (st, exists) in stage_avail {
                                let is_cur_pinned = pinned_stage == Some(st);
                                let is_st_fail = failed_stage_only == Some(st);
                                let mut text = st.menu_label().to_owned();
                                if is_st_fail {
                                    text.push_str("（失败）");
                                }
                                if !exists {
                                    text.push_str("（暂无）");
                                } else if is_cur_pinned {
                                    text = format!("✓ {text}");
                                }
                                let o_st = owner_menu.clone();
                                let t_st = tid_menu.clone();
                                menu =
                                    menu.item(PopupMenuItem::new(text).disabled(!exists).on_click(
                                        move |_, _, cx| {
                                            let _ = o_st.update(cx, |v, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.set_repo_log_stage(&t_st, Some(st));
                                                    cx.notify();
                                                }
                                            });
                                        },
                                    ));
                            }
                            menu
                        }),
                );

            let close_btn = div()
                .id(("cicd-log-tab-close", tidx))
                .flex_shrink_0()
                .size(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(t_log.muted_foreground)
                .hover(|s| s.bg(t_log.muted).text_color(t_log.foreground))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(o) = &mut v.ops {
                        o.cicd.close_repo_log_tab(&tid_close);
                        cx.notify();
                    }
                }))
                .child(shell::icon("x").size(px(11.)));

            log_tabs = log_tabs.child(
                h_flex()
                    .id(("cicd-log-repo-tab", tidx))
                    .flex_shrink_0()
                    .h(px(26.))
                    .pl_2()
                    .pr_1()
                    .gap_1()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if tab_active && is_fail {
                        t_log.danger.opacity(0.46)
                    } else if tab_active {
                        t_log.primary.opacity(0.42)
                    } else if is_fail {
                        t_log.danger.opacity(0.30)
                    } else {
                        transparent_black()
                    })
                    .bg(if tab_active {
                        t_log.popover
                    } else if is_fail {
                        t_log.danger.opacity(0.06)
                    } else {
                        transparent_black()
                    })
                    .when(tab_active, |el| el.shadow_xs())
                    .cursor_pointer()
                    .hover(|s| {
                        if tab_active {
                            s
                        } else {
                            s.bg(t_log.list_hover)
                        }
                    })
                    .tooltip(move |w, cx| Tooltip::new(tlabel_tip.clone()).build(w, cx))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(o) = &mut v.ops {
                                o.cicd.close_repo_log_tab(&tid_mid);
                                cx.notify();
                            }
                        }),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.open_repo_log_tab(&tid_select, None);
                            cx.notify();
                        }
                    }))
                    .child(if is_live_dot {
                        shell::pulse_dot(("cicd-log-tab-dot", tidx), dot_color).into_any_element()
                    } else {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(dot_color)
                            .into_any_element()
                    })
                    .child(
                        div()
                            .max_w(px(160.))
                            .truncate()
                            .text_xs()
                            .font_weight(if tab_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if tab_active && is_fail {
                                t_log.danger
                            } else if tab_active {
                                t_log.foreground
                            } else {
                                t_log.muted_foreground
                            })
                            .child(tlabel),
                    )
                    .child(stage_btn)
                    .child(close_btn),
            );
        }

        if !closed_log_items.is_empty() || state.open_log_repos.len() > 1 {
            let owner_mgr = owner_tabs.clone();
            let closed_list = closed_log_items.clone();
            let has_open = !state.open_log_repos.is_empty();
            log_tabs = log_tabs.child(
                Button::new("cicd-log-tab-more")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("plus").size(px(12.)))
                    .tooltip("重新打开已关闭仓库日志或批量管理标签")
                    .dropdown_menu(move |mut menu, _, _| {
                        if !closed_list.is_empty() {
                            menu = menu.label("已关闭的仓库日志");
                            for (cid, clabel) in &closed_list {
                                let o_re = owner_mgr.clone();
                                let id_re = cid.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(clabel.clone())
                                        .icon(shell::menu_icon("file-text"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o_re.update(cx, |v, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.open_repo_log_tab(&id_re, None);
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                );
                            }
                            menu = menu.separator();
                            let o_all = owner_mgr.clone();
                            menu = menu.item(
                                PopupMenuItem::new("打开全部仓库标签")
                                    .icon(shell::menu_icon("layers"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o_all.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops {
                                                o.cicd.reopen_all_log_repos();
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                        if has_open {
                            let o_cls = owner_mgr.clone();
                            menu = menu.item(
                                PopupMenuItem::new("关闭全部仓库标签")
                                    .icon(shell::menu_icon("x"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o_cls.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops {
                                                o.cicd.close_all_log_repos();
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            );
        }

        let mut log_el = v_flex()
            .id("cicd-log-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&state.log_scroll)
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                if let Some(o) = &mut v.ops {
                    let dy = ev.delta.pixel_delta(px(18.)).y;
                    if dy > px(0.) && o.cicd.log_follow {
                        o.cicd.log_follow = false;
                        cx.notify();
                    } else if dy < px(0.)
                        && !o.cicd.log_follow
                        && shell::is_scroll_near_bottom(&o.cicd.log_scroll)
                    {
                        o.cicd.log_follow = true;
                        cx.notify();
                    }
                }
            }))
            .p_3()
            .pr(px(16.))
            .gap(px(2.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .line_height(px(18.))
            .bg(cx.theme().muted.opacity(0.2));
        if shown_logs.is_empty() {
            log_el = log_el.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(if state.log_tab == LogViewTab::Summary {
                        "选择仓库目标及源码来源（主检出 / 工作树 / 发布分支 / 挑提交），点击「预演」「仅构建」「仅发布」或「构建并发布」查看实时输出。"
                    } else {
                        "当前标签暂无日志输出。"
                    }),
            );
        } else {
            for line in shown_logs {
                log_el = log_el.child(div().whitespace_normal().child(line.clone()));
            }
        }
        let log_tab_hash = {
            let mut h = DefaultHasher::new();
            match &state.log_tab {
                LogViewTab::Summary => 0u8.hash(&mut h),
                LogViewTab::Repo(id) => {
                    1u8.hash(&mut h);
                    id.hash(&mut h);
                    if let Some((_, st, _)) = state.resolved_active_log_source() {
                        st.hash(&mut h);
                    }
                }
            }
            h.finish()
        };
        let log_section = v_flex()
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .child(log_bar)
            .child(log_tabs)
            .child(shell::enter_fade(
                ("cicd-log-stage", log_tab_hash),
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(shell::log_scroll_box(
                        "cicd-log-vbar",
                        &state.log_scroll,
                        log_el,
                    )),
            ));
        let dragging_vsplit = state.dragging_log_split.is_some();
        let right_pane = if let Some(sum_el) = summary_panel
            && !state.log_maximized
        {
            let resize_handle = div()
                .id("cicd-log-vresize")
                .w_full()
                .h(px(9.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_row_resize()
                .border_t_1()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.65))
                .bg(cx.theme().muted.opacity(0.22))
                .hover(|s| s.bg(cx.theme().primary.opacity(0.10)))
                .tooltip(|w, cx| {
                    Tooltip::new("上下拖拽调节日志窗口高度 · 双击还原默认高度").build(w, cx)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(o) = &mut v.ops {
                            o.cicd.dragging_log_split = Some((ev.position.y.as_f32(), summary_h));
                            cx.notify();
                        }
                    }),
                )
                .on_click(cx.listener(|v, ev: &ClickEvent, _, cx| {
                    if ev.click_count() >= 2
                        && let Some(o) = &mut v.ops
                    {
                        o.cicd.summary_height = None;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .w(px(40.))
                        .h(px(3.))
                        .rounded_full()
                        .bg(if dragging_vsplit {
                            cx.theme().primary
                        } else {
                            cx.theme().border
                        }),
                );
            right_pane
                .child(sum_el)
                .child(resize_handle)
                .child(log_section)
        } else {
            right_pane.child(log_section)
        };

        let target_left_w = if state.war_room { 0.0 } else { 580.0 };
        let left_w = shell::spring_f32("cicd-left-w", target_left_w, 260, 0.90, 0.5, window, cx);
        let group = h_flex()
            .w_full()
            .h_full()
            .min_h_0()
            .when(left_w > 1.0, |row| {
                row.child(
                    left_pane
                        .w(px(left_w))
                        .flex_grow_0()
                        .flex_shrink_0()
                        .border_r_1()
                        .border_color(cx.theme().border),
                )
            })
            .child(right_pane.flex_1().min_w_0());

        // 当前环境部署目标信息条（紧凑元数据条，点击打开右侧详情抽屉）
        let server_banner = {
            let mut bar = h_flex()
                .flex_shrink_0()
                .w_full()
                .h(px(28.))
                .px_3()
                .gap_2()
                .overflow_hidden()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.65))
                .bg(cx.theme().muted.opacity(0.14));
            if let Some(pv) = state.current_env_preview() {
                let s = &pv.server;
                let use_local = pv.from_conf_fallback
                    && env
                        .and_then(|e| e.deploy_script.as_deref())
                        .is_some_and(|x| !x.trim().is_empty());
                let mut paths_parts = vec![format!("上传 {}", s.remote_upload_dir)];
                if !s.remote_app_dir.trim().is_empty() {
                    paths_parts.push(format!("目录 {}", s.remote_app_dir.trim()));
                }
                if !s.remote_script.trim().is_empty() {
                    paths_parts.push(format!("脚本 {}", s.remote_script.trim()));
                }
                let paths_summary = paths_parts.join("  ·  ");
                let paths_tip = paths_parts.join("\n");
                bar = bar
                    .child(div().flex_shrink_0().child(shell::badge(
                        if pv.from_conf_fallback {
                            "已从 .conf 识别"
                        } else {
                            "原生 SSH/SCP"
                        },
                        if pv.from_conf_fallback {
                            shell::Tone::Warning
                        } else {
                            shell::Tone::Primary
                        },
                        cx,
                    )))
                    .when(use_local, |b| {
                        b.child(div().flex_shrink_0().child(shell::badge(
                            "当前走本地脚本",
                            shell::Tone::Neutral,
                            cx,
                        )))
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(format!("{}@{}:{}", s.user.trim(), s.host.trim(), s.port)),
                    )
                    .child(div().flex_shrink_0().child(shell::badge(
                        format!(
                            "{}{}",
                            s.auth_mode.label(),
                            if s.use_sudo { " + sudo" } else { "" }
                        ),
                        shell::Tone::Neutral,
                        cx,
                    )))
                    .child(
                        div()
                            .id("cicd-banner-paths")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .font_family(cx.theme().mono_font_family.clone())
                            .tooltip(move |w, cx| Tooltip::new(paths_tip.clone()).build(w, cx))
                            .child(paths_summary),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .items_center()
                            .when(pv.conf_exists, |b| {
                                b.child(shell::badge(
                                    if pv.conf_is_0600 { "0600" } else { "非 0600" },
                                    if pv.conf_is_0600 {
                                        shell::Tone::Success
                                    } else {
                                        shell::Tone::Danger
                                    },
                                    cx,
                                ))
                            })
                            .when(pv.has_ssh_password, |b| {
                                b.child(shell::badge("SSH 密码已配", shell::Tone::Success, cx))
                            })
                            .when_some(
                                env.and_then(|e| e.deploy_script.clone())
                                    .filter(|s| !s.trim().is_empty()),
                                |b, ls| {
                                    b.child(
                                        Button::new("cicd-banner-view-local")
                                            .xsmall()
                                            .ghost()
                                            .label("本地脚本")
                                            .tooltip("查看本地发布脚本")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                v.open_bash_script_editor(
                                                    PathBuf::from(&ls),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("cicd-banner-detail")
                                    .xsmall()
                                    .ghost()
                                    .label("详情")
                                    .tooltip("打开右侧服务器详情抽屉")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(WorkspaceEvent::OpenRightDrawer(
                                            spatial::DrawerKind::CicdServer,
                                        ));
                                    })),
                            )
                            .child(
                                Button::new("cicd-banner-edit-srv")
                                    .xsmall()
                                    .outline()
                                    .label("编辑服务器")
                                    .disabled(busy)
                                    .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
                            ),
                    );
            } else if let Some(ls) = env
                .and_then(|e| e.deploy_script.clone())
                .filter(|s| !s.trim().is_empty())
            {
                let ls_tip = ls.clone();
                bar = bar
                    .child(div().flex_shrink_0().child(shell::badge(
                        "本地发布脚本",
                        shell::Tone::Neutral,
                        cx,
                    )))
                    .child(
                        div()
                            .id("cicd-banner-local-path")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .tooltip(move |w, cx| Tooltip::new(ls_tip.clone()).build(w, cx))
                            .child(ls.clone()),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new("cicd-banner-view-ls2")
                                    .xsmall()
                                    .ghost()
                                    .label("查看脚本")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_bash_script_editor(PathBuf::from(&ls), w, cx);
                                    })),
                            )
                            .child(
                                Button::new("cicd-banner-cfg-srv")
                                    .xsmall()
                                    .outline()
                                    .label("配置服务器")
                                    .disabled(busy)
                                    .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
                            ),
                    );
            } else {
                bar = bar
                    .child(div().flex_shrink_0().child(shell::badge(
                        "未配置部署目标",
                        shell::Tone::Warning,
                        cx,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("当前环境尚未配置服务器 SSH、上传目录或发布脚本"),
                    )
                    .child(
                        Button::new("cicd-banner-setup-srv")
                            .xsmall()
                            .primary()
                            .label("配置服务器")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
                    );
            }
            bar
        };

        let stage_key = ((state.tab as u64) << 16) | state.active_env as u64;
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(top_bar)
            .child(action_bar)
            .child(server_banner)
            .child(shell::enter_fade(
                ("cicd-stage", stage_key),
                h_flex().flex_1().min_h_0().w_full().h_full().child(group),
            ))
            .into_any_element()
    }
}

/// 辅助读取 `Cell<bool>`，保持弹窗闭包简明。
fn req_s_val(cell: &std::rc::Rc<std::cell::Cell<bool>>) -> bool {
    cell.get()
}

/// 对已完成运行中的历史遗留进行中阶段做只读归一化展示（避免结束后仍显示「上传中」）。
fn effective_target_stage(
    stage: TargetStage,
    run_running: bool,
    run_cancelled: bool,
) -> TargetStage {
    if run_running {
        return stage;
    }
    if matches!(
        stage,
        TargetStage::Pending
            | TargetStage::Preflight
            | TargetStage::Building
            | TargetStage::Verifying
            | TargetStage::Uploading
            | TargetStage::Uploaded
            | TargetStage::Deploying
    ) {
        if run_cancelled {
            TargetStage::Cancelled
        } else {
            TargetStage::Skipped
        }
    } else {
        stage
    }
}

/// 推导失败目标所在的流水线阶段序号（1..=5，优先使用后端持久化 `failed_stage` 并兼容历史记录）。
fn failed_stage_rank(rec: &TargetRunRecord) -> u8 {
    if let Some(s) = rec.failed_stage {
        return match s {
            TargetStage::Preflight => 1,
            TargetStage::Building => 2,
            TargetStage::Verifying => 3,
            TargetStage::Uploading | TargetStage::Uploaded => 4,
            TargetStage::Deploying => 5,
            _ => 1,
        };
    }
    if rec.cd_log_path.is_some() || rec.cd_exit_code.is_some() {
        return 5;
    }
    if rec.upload_log_path.is_some()
        || rec.remote_staged_path.is_some()
        || rec.stage == TargetStage::Uploaded
    {
        return 4;
    }
    if rec.artifact_bytes.is_some() {
        return 3;
    }
    if rec.error.as_deref().is_some_and(|e| {
        e.contains("预检")
            || e.contains("未提交")
            || e.contains("SSH")
            || e.contains("凭据")
            || e.contains("锁定")
            || e.contains("配置")
    }) {
        return 1;
    }
    if rec.build_log_path.is_some() {
        return 2;
    }
    1
}

/// 判断目标是否已产生任意阶段的日志文件。
fn target_has_any_log(rec: &TargetRunRecord) -> bool {
    rec.build_log_path.is_some() || rec.upload_log_path.is_some() || rec.cd_log_path.is_some()
}

/// 按目标失败阶段选择对应的日志阶段与文件路径。
fn failed_log_stage_for(rec: &TargetRunRecord) -> Option<(RepoLogStage, String)> {
    if rec.cd_exit_code.is_some_and(|c| c != 0)
        && let Some(path) = rec.cd_log_path.clone()
    {
        return Some((RepoLogStage::Cd, path));
    }
    if let Some(path) = rec.upload_log_path.clone()
        && rec.cd_log_path.is_none()
    {
        return Some((RepoLogStage::Upload, path));
    }
    if let Some(path) = rec.cd_log_path.clone()
        && rec
            .error
            .as_deref()
            .is_some_and(|e| e.contains("CD") || e.contains("部署") || e.contains("健康检查"))
    {
        return Some((RepoLogStage::Cd, path));
    }
    rec.build_log_path
        .clone()
        .map(|path| (RepoLogStage::Build, path))
}

/// 解析仓库标签生效的日志阶段与文件路径（显式锁定优先，否则失败阶段或最新 `CD → 上传 → 构建`）。
fn resolve_repo_log_stage(
    rec: &TargetRunRecord,
    pinned: Option<RepoLogStage>,
) -> Option<(RepoLogStage, String)> {
    if let Some(stage) = pinned
        && let Some(path) = stage.path_for(rec)
    {
        return Some((stage, path.to_owned()));
    }
    if rec.stage == TargetStage::Failed
        && let Some(pair) = failed_log_stage_for(rec)
    {
        return Some(pair);
    }
    for stage in [RepoLogStage::Cd, RepoLogStage::Upload, RepoLogStage::Build] {
        if let Some(path) = stage.path_for(rec) {
            return Some((stage, path.to_owned()));
        }
    }
    None
}

/// 按 Unicode 字符数温和截断长按钮标签，避免撑爆目标矩阵行宽。
fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LogViewTab, RepoLogStage, TargetRunRecord, TargetStage, resolve_repo_log_stage,
        target_has_any_log,
    };
    use std::collections::BTreeSet;

    fn sample_rec(id: &str, b: bool, u: bool, c: bool) -> TargetRunRecord {
        TargetRunRecord {
            id: id.into(),
            repo_rel: id.into(),
            label: id.into(),
            build_log_path: b.then(|| format!("/tmp/{id}-build.log")),
            upload_log_path: u.then(|| format!("/tmp/{id}-upload.log")),
            cd_log_path: c.then(|| format!("/tmp/{id}-cd.log")),
            ..Default::default()
        }
    }

    #[test]
    fn resolve_repo_log_stage_prefers_pinned_then_failed_then_latest() {
        let mut rec = sample_rec("api", true, true, true);
        rec.stage = TargetStage::Passed;
        assert_eq!(
            resolve_repo_log_stage(&rec, None).map(|(s, _)| s),
            Some(RepoLogStage::Cd)
        );
        assert_eq!(
            resolve_repo_log_stage(&rec, Some(RepoLogStage::Build)).map(|(s, _)| s),
            Some(RepoLogStage::Build)
        );
        let up_only = sample_rec("web", true, true, false);
        assert_eq!(
            resolve_repo_log_stage(&up_only, None).map(|(s, _)| s),
            Some(RepoLogStage::Upload)
        );
        assert_eq!(
            resolve_repo_log_stage(&up_only, Some(RepoLogStage::Cd)).map(|(s, _)| s),
            Some(RepoLogStage::Upload)
        );
        let mut fail_build = sample_rec("pad", true, false, false);
        fail_build.stage = TargetStage::Failed;
        assert_eq!(
            resolve_repo_log_stage(&fail_build, None).map(|(s, _)| s),
            Some(RepoLogStage::Build)
        );
        assert!(!target_has_any_log(&sample_rec(
            "empty", false, false, false
        )));
    }

    #[test]
    fn close_tab_helper_invariants_match_neighbor_selection() {
        let mut open = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let mut closed = BTreeSet::new();
        let mut active = LogViewTab::Repo("b".into());
        if let Some(pos) = open.iter().position(|x| x == "b") {
            open.remove(pos);
            closed.insert("b".to_owned());
            active = open
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|p| open.get(p)))
                .cloned()
                .map_or(LogViewTab::Summary, LogViewTab::Repo);
        }
        assert_eq!(open, vec!["a", "c"]);
        assert!(closed.contains("b"));
        assert_eq!(active, LogViewTab::Repo("c".into()));
    }
}
