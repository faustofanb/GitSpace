//! 本地与远端一体化 CI/CD 工作台。支持按仓库独立配置构建命令、产物路径与发布目标，
//! 支持每个仓库自由选取「主检出 / 任务工作树 / 任意本地分支（隔离构建）」，
//! 具备 5 阶段状态进度、Dry-Run 预演、全构建闸门、独立流式日志实体与最近运行历史。

mod dialogs;
mod drawers;
mod log_view;
mod panel;
mod remote_console;
mod run;

use super::*;
use gitspace_workspace::{
    CdToolOverrides, CicdEvent, CicdResources, CicdRunContext, CicdRunMode, CicdRunRecord,
    CicdSource, CicdTargetRequest, CicdWorkspaceConfig, DeployEnv, DeployStage, DirtyBranchPolicy,
    EnvServerCredentials, EnvServerPreview, MiseTasksSnapshot, ParsedBashScript, RemoteOpKind,
    ServerSshConfig, SshAuthMode, TargetRunRecord, TargetStage, discover_bash_deploy_scripts,
    discover_mise_tasks, effective_deploy_stage, execute_cicd_run_with_context,
    extract_cicd_config_from_deploy_dir, format_bytes, load_env_from_conf, normalize_conf_prefix,
    read_log_tail_lines, resolve_build_plan, resolve_deploy_plan, resolve_env_server_preview,
    seed_cicd_targets, sync_env_to_conf, validate_server_ssh_config,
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
pub(super) use log_view::{CicdLogEvent, CicdLogView};
pub(super) use remote_console::RemoteOpsConsoleView;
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

/// 单个仓库可选的检出目录与全部本地分支快照（复用工作区门面 DTO）。
pub(in crate::preview) type RepoSourceChoices = gitspace_workspace::facade::CicdRepoChoices;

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
/// 高频日志输出与远端运维控制台已拆为独立 GPUI `Entity` 以隔离局部重绘。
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
    pub(super) active_run: Option<CicdRunRecord>,
    pub(in crate::preview) runs: Vec<CicdRunRecord>,
    /// 静态发现的外部独立 Bash CI/CD 脚本列表。
    pub(in crate::preview) bash_scripts: Vec<ParsedBashScript>,
    /// 本地 `mise` 任务扫描快照（打开「流水线」编排弹窗时按需刷新）。
    pub(in crate::preview) mise_tasks: MiseTasksSnapshot,
    /// 各环境对应的非敏感服务器部署目标预览缓存（与 `config.environments` 等长）。
    pub(in crate::preview) env_previews: Vec<Option<EnvServerPreview>>,
    /// 独立流式执行日志面板实体（高频日志更新仅重绘本实体）。
    pub(super) log_view: Entity<CicdLogView>,
    /// 订阅日志面板发出的布局与标签协作事件。
    _log_sub: Subscription,
    /// 独立远端运维 ANSI 净化输出控制台实体。
    pub(super) remote_console: Entity<RemoteOpsConsoleView>,
    /// 用户手动拖拽调整后的摘要/态势区高度（px）；`None` 时按编排/战情模式自动取默认高度。
    pub(in crate::preview) summary_height: Option<f32>,
    /// 当前正在拖拽日志分栏分割线时的起始 `(mouse_y, start_summary_h)`。
    pub(in crate::preview) dragging_log_split: Option<(f32, f32)>,
    /// 服务器运维台抽屉当前标签（0 状态 / 1 备份与回滚 / 2 服务日志 / 3 快捷启停）。
    pub(super) remote_ops_tab: u8,
    /// 服务器运维台当前选中模块（`jar` / `frontend` / `service`）。
    pub(super) remote_ops_module: String,
    /// 服务器运维台当前输入的目标名或版本号。
    pub(super) remote_ops_target: String,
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
    /// 委托共享工作区门面执行 CI/CD 只读扫描（配置对齐、检出/分支、历史与脚本发现）。
    pub(super) fn scan(
        db: &LocalRegistry,
        catalog: &gitspace_application::Catalog,
        key: WorkspaceKey,
    ) -> io::Result<CicdScanOutput> {
        let snap = gitspace_workspace::facade::scan_cicd_workspace(db, catalog, key)?;
        Ok((snap.config, snap.choices, snap.runs, snap.bash_scripts))
    }

    /// 构造新建状态并初始化独立的日志与远端控制台 GPUI 实体。
    pub(super) fn new(
        config: CicdWorkspaceConfig,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
        bash_scripts: Vec<ParsedBashScript>,
        dismissed_run_id: Option<&str>,
        cx: &mut Context<WorkspacePreview>,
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
        let header = active_run.as_ref().map(CicdLogView::format_run_header);
        let init_targets = live_targets.clone();
        let log_view = cx.new(|_| CicdLogView::new(live_logs, init_targets, header));
        let _log_sub = cx.subscribe(&log_view, |v, _, ev: &CicdLogEvent, cx| match ev {
            CicdLogEvent::AdjustSummaryHeight(delta) => {
                if let Some(o) = &mut v.ops {
                    let default_sum_h = if o.cicd.war_room { 152.0 } else { 196.0 };
                    let cur = o
                        .cicd
                        .summary_height
                        .unwrap_or(default_sum_h)
                        .clamp(64.0, 520.0);
                    o.cicd.summary_height = Some((cur + *delta).clamp(64.0, 520.0));
                    cx.notify();
                }
            }
            CicdLogEvent::ToggleMaximize | CicdLogEvent::ActiveTabChanged => {
                cx.notify();
            }
        });
        let remote_console = cx.new(|_| RemoteOpsConsoleView::new());
        let env_previews = config
            .environments
            .iter()
            .map(resolve_env_server_preview)
            .collect();
        Self {
            tab: CicdTab::Local,
            config,
            active_env: 0,
            sources,
            choices,
            selected,
            extras,
            live_targets,
            active_run,
            runs,
            bash_scripts,
            mise_tasks: MiseTasksSnapshot::default(),
            env_previews,
            log_view,
            _log_sub,
            remote_console,
            summary_height: None,
            dragging_log_split: None,
            remote_ops_tab: 0,
            remote_ops_module: "jar".into(),
            remote_ops_target: String::new(),
            war_room: false,
            running: false,
            cancelling: false,
            cancel: None,
        }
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

    /// 构造本次待执行的目标请求（若传入 `only_ids` 则仅包含失败重试子集）。
    fn build_requests(&self, only_ids: Option<&BTreeSet<String>>) -> Vec<CicdTargetRequest> {
        let mut reqs = Vec::new();
        for t in &self.config.targets {
            let include = match only_ids {
                Some(set) => set.contains(&t.id),
                None => self.selected.contains(&t.id),
            };
            if !include {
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

/// 目标状态对应的语义徽章色调。
pub(in crate::preview) fn stage_tone(stage: TargetStage) -> shell::Tone {
    match stage {
        TargetStage::Pending => shell::Tone::Neutral,
        TargetStage::Preflight
        | TargetStage::Building
        | TargetStage::Verifying
        | TargetStage::Uploading
        | TargetStage::Uploaded
        | TargetStage::Deploying => shell::Tone::Primary,
        TargetStage::Passed => shell::Tone::Success,
        TargetStage::Failed => shell::Tone::Danger,
        TargetStage::Skipped | TargetStage::Cancelled => shell::Tone::Warning,
    }
}

/// 供同级子模块复用的命令行分词辅助函数。
pub(super) fn split_argv_pub(raw: &str) -> Vec<String> {
    split_argv(raw)
}

/// 轻量拆分命令行参数（支持单引号与双引号）。
fn split_argv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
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
