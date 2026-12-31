//! 本地与远端一体化 CI/CD 工作台。支持按仓库独立配置构建命令、产物路径与发布目标，
//! 支持每个仓库自由选取「主检出 / 任务工作树 / 任意本地分支（隔离构建）」，
//! 具备 5 阶段状态进度、Dry-Run 预演、全构建闸门、独立流式日志实体与最近运行历史。

mod config_center;
mod drawers;
mod log_view;
mod panel;
mod remote_console;
mod run;
mod studio;
mod war_room;

use super::*;
use gitspace_domain::cicd::{
    self as cicd_v2, CicdRunEventV2, CicdWorkspaceConfigV2, ConnectionKind, ConnectionProfile,
    DependencyTrigger, DirtyPolicyV2, EnvironmentProfile, JobDependency, JobRunRecord, JobSpec,
    JobStatus, PipelineSpec, RunRecordV2, StepBadgeTone, StepKind, StepPhase, StepRunRecord,
    StepSpec, StepStatus,
};
use gitspace_workspace::{
    CdToolOverrides, CicdRunContextV2, CicdRunMode, CicdRunRecord, CicdSource, CicdWorkspaceConfig,
    DeployEnv, EnvServerCredentials, EnvServerPreview, JobSourceBinding, JobTemplateKind,
    MiseTasksSnapshot, ParsedBashScript, RemoteOpKind, ServerSshConfig, SshAuthMode,
    TargetRunRecord, TargetStage, build_job_from_template, discover_bash_deploy_scripts,
    discover_mise_tasks, execute_pipeline_run, extract_v2_from_deploy_dir, format_bytes,
    normalize_conf_prefix, project_v2_to_v1, read_log_tail_lines, reconcile_v2_config,
    resolve_env_server_preview, safe_output_badge_value, seed_v2_config, sync_env_to_conf,
};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Editor, EditorState, Input, InputState},
    switch::Switch,
};
pub(super) use log_view::{CicdLogEvent, CicdLogView};
pub(super) use remote_console::RemoteOpsConsoleView;
use std::hash::Hash;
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

/// 本地 CI/CD 三视图模式（严格分离编排画布、战情日志与统一配置）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::preview) enum CicdViewMode {
    /// 可视化 DAG 编排画布 + 右侧节点配置 Inspector（绝不显示日志）。
    #[default]
    Studio,
    /// 实时 DAG 态势图 + Step 时间轴 + 流式日志。
    WarRoom,
    /// 统一 4 分类配置中心。
    Config,
}

/// 统一配置中心左侧四大分类。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::preview) enum CicdConfigSection {
    #[default]
    Environments,
    Runner,
    Toolchain,
    TemplatesScripts,
}

/// 编排工作台主视图形态（二维服务泳道矩阵 vs 自由 DAG 图谱）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::preview) enum StudioLayoutMode {
    /// 默认：横向服务泳道 × 纵向阶段列二维矩阵（方案 C）。
    #[default]
    Matrix,
    /// 自由拖拽节点与拉线连线的 DAG 图谱画布。
    Graph,
}

/// 画布中正在拖拽移动位置的节点快照。
#[derive(Clone, Debug)]
pub(in crate::preview) struct DraggingDagNode {
    pub(in crate::preview) job_id: String,
    pub(in crate::preview) start_mouse: (f32, f32),
    pub(in crate::preview) start_pos: (f32, f32),
    pub(in crate::preview) moved: bool,
}

/// 画布中正在从输出端口拉线建立依赖的状态。
#[derive(Clone, Debug)]
pub(in crate::preview) struct WiringDagEdge {
    pub(in crate::preview) from_job_id: String,
    pub(in crate::preview) cursor_canvas: (f32, f32),
    pub(in crate::preview) hover_target_id: Option<String>,
    pub(in crate::preview) would_cycle: bool,
}

/// 本区本地 CI/CD 运行时状态（严格隔离在单一工作区内）。
/// 高频日志输出与远端运维控制台已拆为独立 GPUI `Entity` 以隔离局部重绘。
pub(in crate::preview) struct CicdState {
    pub(super) tab: CicdTab,
    pub(in crate::preview) view_mode: CicdViewMode,
    pub(in crate::preview) config: CicdWorkspaceConfig,
    pub(in crate::preview) config_v2: CicdWorkspaceConfigV2,
    /// 写入失败时保留同工作区草稿，异步刷新不可悄悄覆盖。
    pub(super) unsaved: bool,
    pub(in crate::preview) active_env: usize,
    /// 各仓库当前选中的打包部署源码来源（键：`repo_rel`）。
    pub(super) sources: BTreeMap<String, CicdSource>,
    /// 各仓库可切换的工作树与本地分支清单（键：`repo_rel`）。
    pub(in crate::preview) choices: BTreeMap<String, RepoSourceChoices>,
    /// 当前勾选的主目标 ID 集合（兼容 v1 视图）。
    pub(super) selected: BTreeSet<String>,
    /// 当前勾选附属产物的目标 ID 集合（兼容 v1 视图）。
    pub(super) extras: BTreeSet<String>,
    /// 正在运行或最近一次查看的运行记录（兼容投影）。
    pub(in crate::preview) live_targets: Vec<TargetRunRecord>,
    pub(super) active_run: Option<CicdRunRecord>,
    pub(in crate::preview) runs: Vec<CicdRunRecord>,
    /// v2 DAG 运行态与历史记录。
    pub(in crate::preview) live_jobs: Vec<JobRunRecord>,
    pub(in crate::preview) active_run_v2: Option<RunRecordV2>,
    pub(in crate::preview) runs_v2: Vec<RunRecordV2>,
    /// Studio 画布平移、缩放、原点与交互状态。
    pub(in crate::preview) studio_layout: StudioLayoutMode,
    pub(in crate::preview) studio_pan: (f32, f32),
    pub(in crate::preview) studio_zoom: f32,
    pub(in crate::preview) canvas_origin: std::rc::Rc<std::cell::Cell<(f32, f32)>>,
    pub(in crate::preview) canvas_size: std::rc::Rc<std::cell::Cell<(f32, f32)>>,
    /// 勾选/关闭细粒度节点时是否自动联动同组件或产物/输出上下游。
    pub(in crate::preview) smart_link_select: bool,
    pub(in crate::preview) selected_job_id: Option<String>,
    pub(in crate::preview) selected_edge: Option<(String, String)>,
    pub(in crate::preview) inspector_tab: u8,
    pub(in crate::preview) inspector_collapsed: bool,
    pub(in crate::preview) expanded_step_id: Option<String>,
    pub(in crate::preview) dragging_node: Option<DraggingDagNode>,
    pub(in crate::preview) panning_canvas: Option<((f32, f32), (f32, f32))>,
    pub(in crate::preview) wiring_edge: Option<WiringDagEdge>,
    /// WarRoom 节点与步骤联动选中状态。
    pub(in crate::preview) war_selected_job_id: Option<String>,
    pub(in crate::preview) war_selected_step_id: Option<String>,
    /// Config 统一配置中心导航与当前选中环境。
    pub(in crate::preview) config_section: CicdConfigSection,
    pub(in crate::preview) config_env_idx: usize,
    /// 静态发现的外部独立 Bash CI/CD 脚本列表。
    pub(in crate::preview) bash_scripts: Vec<ParsedBashScript>,
    /// 本地 `mise` 任务扫描快照（打开「配置 → 模板与脚本」时按需异步刷新）。
    pub(in crate::preview) mise_tasks: MiseTasksSnapshot,
    /// 是否正在后台扫描 `mise` 任务。
    pub(in crate::preview) probing_mise_tasks: bool,
    /// 后台异步探测的工具链状态快照（避免 `render()` 内执行 `stat()` / 登录 Shell）。
    pub(in crate::preview) cached_toolchains: Option<gitspace_workspace::ToolchainStatus>,
    /// 是否正在后台探测工具链。
    pub(in crate::preview) probing_toolchains: bool,
    /// `persist_cicd_config_v2` 串行 CAS 保存队列状态（防止连续开关点击引发修订号冲突）。
    pub(in crate::preview) persist_in_flight: bool,
    /// 排队等待在当前保存完成后合并写入的最新回执消息。
    pub(in crate::preview) persist_pending_msg: Option<String>,
    /// 各环境对应的非敏感服务器部署目标预览缓存（与 `config.environments` 等长）。
    pub(in crate::preview) env_previews: Vec<Option<EnvServerPreview>>,
    /// 独立流式执行日志面板实体（高频日志更新仅重绘本实体）。
    pub(super) log_view: Entity<CicdLogView>,
    /// 订阅日志面板发出的布局与标签协作事件。
    _log_sub: Subscription,
    /// 独立远端运维 ANSI 净化输出控制台实体。
    pub(super) remote_console: Entity<RemoteOpsConsoleView>,
    /// 用户手动拖拽调整后的战情 DAG 态势区高度（px）。
    pub(in crate::preview) summary_height: Option<f32>,
    /// 当前正在拖拽日志分栏分割线时的起始 `(mouse_y, start_summary_h)`。
    pub(in crate::preview) dragging_log_split: Option<(f32, f32)>,
    /// 服务器运维台抽屉当前标签（0 状态 / 1 备份与回滚 / 2 服务日志 / 3 快捷启停）。
    pub(super) remote_ops_tab: u8,
    /// 服务器运维台当前选中模块（`jar` / `frontend` / `service`）。
    pub(super) remote_ops_module: String,
    /// 服务器运维台当前输入的目标名或版本号。
    pub(super) remote_ops_target: String,
    pub(in crate::preview) running: bool,
    /// 单次运行递增代次，用于防止重载 `Ops` 后旧轮询线程串台覆盖新状态。
    pub(in crate::preview) run_gen: u64,
    /// 用户是否已点击「立即中止」，用于防止重复点击并即时呈现中止中反馈。
    pub(in crate::preview) cancelling: bool,
    pub(in crate::preview) cancel: Option<Arc<AtomicBool>>,
}

impl Drop for CicdState {
    fn drop(&mut self) {
        if let Some(flag) = &self.cancel {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

impl CicdState {
    /// 构造新建状态并初始化独立的日志与远端控制台 GPUI 实体。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        config: CicdWorkspaceConfig,
        config_v2: CicdWorkspaceConfigV2,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
        runs_v2: Vec<RunRecordV2>,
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
        }
        for (rel, ch) in &choices {
            if let Some(first) = ch.checkouts.first() {
                sources.insert(
                    rel.clone(),
                    CicdSource::CurrentCheckout {
                        path: first.path.clone(),
                        label: first.label.clone(),
                    },
                );
            }
        }
        let hide_latest = dismissed_run_id
            .zip(
                runs_v2
                    .first()
                    .map(|r| r.run_id.as_str())
                    .or_else(|| runs.first().map(|r| r.run_id.as_str())),
            )
            .is_some_and(|(d, r)| d == r);
        let active_run = if hide_latest {
            None
        } else {
            runs.first().cloned()
        };
        let active_run_v2 = if hide_latest {
            None
        } else {
            runs_v2.first().cloned()
        };
        let live_targets = active_run
            .as_ref()
            .map(|r| r.targets.clone())
            .unwrap_or_default();
        let live_jobs = active_run_v2
            .as_ref()
            .map(|r| r.jobs.clone())
            .unwrap_or_default();
        let live_logs = active_run_v2
            .as_ref()
            .map(|r| r.log_tail.clone())
            .or_else(|| active_run.as_ref().map(|r| r.log_tail.clone()))
            .unwrap_or_default();
        let header = active_run_v2
            .as_ref()
            .map(|r| {
                format!(
                    "{} · {} · {} · {}",
                    r.started_at,
                    r.pipeline_name,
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
            .or_else(|| active_run.as_ref().map(CicdLogView::format_run_header));
        let init_targets = live_targets.clone();
        let log_view = cx.new(|_| CicdLogView::new(live_logs, init_targets, header));
        let _log_sub = cx.subscribe(&log_view, |v, _, ev: &CicdLogEvent, cx| match ev {
            CicdLogEvent::AdjustSummaryHeight(delta) => {
                if let Some(o) = &mut v.ops {
                    let cur = o.cicd.summary_height.unwrap_or(240.0).clamp(110.0, 560.0);
                    o.cicd.summary_height = Some((cur + *delta).clamp(110.0, 560.0));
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
        let first_job_id = config_v2
            .active_pipeline()
            .and_then(|p| p.jobs.first())
            .map(|j| j.id.clone());
        Self {
            tab: CicdTab::Local,
            view_mode: CicdViewMode::Studio,
            config,
            config_v2,
            unsaved: false,
            active_env: 0,
            sources,
            choices,
            selected,
            extras,
            live_targets,
            active_run,
            runs,
            live_jobs,
            active_run_v2,
            runs_v2,
            studio_layout: StudioLayoutMode::Matrix,
            studio_pan: (0.0, 0.0),
            studio_zoom: 1.0,
            canvas_origin: std::rc::Rc::new(std::cell::Cell::new((0.0, 0.0))),
            canvas_size: std::rc::Rc::new(std::cell::Cell::new((960.0, 560.0))),
            smart_link_select: true,
            selected_job_id: first_job_id,
            selected_edge: None,
            inspector_tab: 0,
            inspector_collapsed: false,
            expanded_step_id: None,
            dragging_node: None,
            panning_canvas: None,
            wiring_edge: None,
            war_selected_job_id: None,
            war_selected_step_id: None,
            config_section: CicdConfigSection::Environments,
            config_env_idx: 0,
            bash_scripts,
            mise_tasks: MiseTasksSnapshot::default(),
            probing_mise_tasks: false,
            cached_toolchains: None,
            probing_toolchains: false,
            persist_in_flight: false,
            persist_pending_msg: None,
            env_previews,
            log_view,
            _log_sub,
            remote_console,
            summary_height: None,
            dragging_log_split: None,
            remote_ops_tab: 0,
            remote_ops_module: "jar".into(),
            remote_ops_target: String::new(),
            running: false,
            run_gen: 0,
            cancelling: false,
            cancel: None,
        }
    }

    /// 重新载入时保留用户当前已选的来源与勾选；当 `preserve_extras=true` 时保留已有分支与脚本避免闪烁。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn merge_refresh(
        &mut self,
        config: CicdWorkspaceConfig,
        config_v2: CicdWorkspaceConfigV2,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
        runs_v2: Vec<RunRecordV2>,
        bash_scripts: Vec<ParsedBashScript>,
        preserve_extras: bool,
    ) {
        if !self.unsaved {
            self.config = config;
            self.config_v2 = config_v2;
        }
        if preserve_extras {
            let old_choices = std::mem::take(&mut self.choices);
            let mut merged = choices;
            for (rel, next_ch) in &mut merged {
                if next_ch.branches.is_empty()
                    && let Some(old_ch) = old_choices.get(rel)
                    && !old_ch.branches.is_empty()
                {
                    next_ch.branches = old_ch.branches.clone();
                }
            }
            self.choices = merged;
        } else {
            self.choices = choices;
            self.bash_scripts = bash_scripts;
        }
        if self.active_env >= self.config_v2.environments.len() {
            self.active_env = 0;
        }
        if self.config_env_idx >= self.config_v2.environments.len() {
            self.config_env_idx = 0;
        }
        let valid_ids: BTreeSet<_> = self.config.targets.iter().map(|t| t.id.clone()).collect();
        self.selected.retain(|id| valid_ids.contains(id));
        self.extras.retain(|id| valid_ids.contains(id));
        for (rel, ch) in &self.choices {
            if !self.sources.contains_key(rel)
                && let Some(first) = ch.checkouts.first()
            {
                self.sources.insert(
                    rel.clone(),
                    CicdSource::CurrentCheckout {
                        path: first.path.clone(),
                        label: first.label.clone(),
                    },
                );
            }
        }
        if !self.running {
            self.runs = runs;
            self.runs_v2 = runs_v2;
        }
        self.refresh_env_previews();
    }

    /// 二阶段后台扫描完成后补填各仓库本地分支清单与外部 Bash 部署脚本列表。
    pub(super) fn apply_detail_extras(
        &mut self,
        branches: BTreeMap<String, Vec<String>>,
        scripts: Vec<ParsedBashScript>,
    ) {
        for (rel, list) in branches {
            if let Some(ch) = self.choices.get_mut(&rel) {
                ch.branches = list;
            }
        }
        self.bash_scripts = scripts;
    }

    /// 当 `config_v2` 变更后同步投影兼容视图 `config` 与 `env_previews`。
    pub(super) fn sync_v1_projection(&mut self) {
        self.config = project_v2_to_v1(&self.config_v2);
        self.refresh_env_previews();
    }

    /// 返回当前活动环境 v2 档案引用。
    pub(in crate::preview) fn current_env_v2(&self) -> Option<&EnvironmentProfile> {
        self.config_v2.environments.get(self.active_env)
    }

    /// 返回当前活动流水线引用。
    pub(in crate::preview) fn active_pipeline(&self) -> Option<&PipelineSpec> {
        self.config_v2.active_pipeline()
    }

    /// 返回当前活动流水线可变引用。
    pub(in crate::preview) fn active_pipeline_mut(&mut self) -> Option<&mut PipelineSpec> {
        self.config_v2.active_pipeline_mut()
    }

    /// 构造 v2 节点源码绑定映射（供 DAG 调度器使用）。
    pub(super) fn build_job_sources(&self) -> BTreeMap<String, JobSourceBinding> {
        let mut map = BTreeMap::new();
        let Some(pipe) = self.active_pipeline() else {
            return map;
        };
        for job in &pipe.jobs {
            let Some(ref rb) = job.repo_binding else {
                continue;
            };
            let Some(ch) = self.choices.get(&rb.repo_rel) else {
                continue;
            };
            let source = self.sources.get(&rb.repo_rel).cloned().or_else(|| {
                ch.checkouts.first().map(|c| CicdSource::CurrentCheckout {
                    path: c.path.clone(),
                    label: c.label.clone(),
                })
            });
            if let Some(source) = source {
                map.insert(
                    job.id.clone(),
                    JobSourceBinding {
                        repo_root: ch.repo_root.clone(),
                        source,
                    },
                );
            }
        }
        map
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

/// 轻量拆分命令行参数（委托领域层纯解析器）。
fn split_argv(raw: &str) -> Vec<String> {
    gitspace_domain::cicd::dsl::split_argv(raw)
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
pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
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
