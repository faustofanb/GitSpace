//! 工作区会话实体。每个已打开的工作区拥有独立的视图状态、异步任务通道、缓存和受限登记句柄。

mod bg_jobs;
mod cache;
mod documents;
mod git;
mod host;
mod image_support;
mod mcp;
mod openers;
mod ops;
mod policy;
mod runtime;
mod settings;
mod shortcuts;
mod spatial;
mod tasks;
mod terminal;
mod work;

use cache::GitCache;
use gitspace_application::policy::{Audit, PolicyPlan, Source};
use gitspace_application::{
    Catalog, Registration, RegistrationPlan, Session, WorkspaceRef, confirm_registration,
    prepare_registration, preview_rule, preview_workspace, reconcile_candidates,
};
use gitspace_domain::{Preview, WorkspaceKey};
use gitspace_workspace::{CancelToken, LocalRegistry, LocalWorkspace, WorkspaceUiState};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable, ThemeMode, WindowExt,
        button::{Button, ButtonVariants},
        dialog::DialogFooter,
        h_flex,
        menu::{DropdownMenu, PopupMenuItem},
        resizable::ResizableState,
        spinner::Spinner,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
pub(crate) use host::AppShell;
use std::collections::BTreeMap;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use tasks::{Lane, ReadLimiter, TaskHub};

use crate::{repositories::Selection, shell};

gpui_kit::actions!(
    gitspace,
    [
        /// 选择客户目录并只读预览。
        ChooseRoot,
        /// 根据当前上下文重新读取。
        RefreshWorkspace,
        /// 收起或停靠详情栏。
        ToggleDetails,
        /// 定位本次扫描的搜索框。
        FindRepository,
        /// 在 Git 页定位可用操作。
        GitCommands,
        /// 打开全局悬浮命令中心。
        OpenCommandCenter,
        /// 切换多仓空间总览卡片墙。
        ToggleOverview,
        /// 收起或展开当前侧边栏。
        ToggleSidebar,
        /// 在当前文件清单定位路径。
        GitFiles,
        /// 切换明暗主题。
        ChangeTheme,
        /// 打开工作区快速切换与新建标签面板。
        NewWorkspaceTab,
        /// 关闭当前工作区标签页。
        CloseWorkspaceTab,
        /// 切换至下一个工作区标签页。
        NextWorkspaceTab,
        /// 切换至上一个工作区标签页。
        PrevWorkspaceTab,
        /// 切换至第 1 个工作区标签页。
        SelectTab1,
        /// 切换至第 2 个工作区标签页。
        SelectTab2,
        /// 切换至第 3 个工作区标签页。
        SelectTab3,
        /// 切换至第 4 个工作区标签页。
        SelectTab4,
        /// 切换至第 5 个工作区标签页。
        SelectTab5,
        /// 切换至第 6 个工作区标签页。
        SelectTab6,
        /// 切换至第 7 个工作区标签页。
        SelectTab7,
        /// 切换至第 8 个工作区标签页。
        SelectTab8,
        /// 切换至第 9 个工作区标签页。
        SelectTab9,
        /// 打开应用与工作区设置页面。
        OpenSettings,
        /// 文档视图：切换阅读/分屏（`⌘E`）。
        DocToggleSplit,
        /// 文档视图：循环切换三态（`⌘⇧E`）。
        DocCycleMode,
        /// 文档视图：显式保存当前编辑文档（`⌘S`）。
        DocSave,
        /// 文档视图：新建知识文档（`⌘N`）。
        DocNew,
        /// 文档视图：阅读历史后退（`⌘[`）。
        DocNavBack,
        /// 文档视图：阅读历史前进（`⌘]`）。
        DocNavForward,
        /// 请求退出应用（拦截并提示运行中服务与终端）。
        QuitApp,
        /// 已解绑或被覆写的快捷键占位动作（无副作用）。
        UnboundShortcut
    ]
);

/// 命令和按钮使用同一状态入口。确认写入不注册默认回车快捷键。
pub(super) fn register_actions(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-o", ChooseRoot, Some("GitSpace")),
        KeyBinding::new("cmd-r", RefreshWorkspace, Some("GitSpace")),
        KeyBinding::new("cmd-shift-d", ToggleDetails, Some("GitSpace")),
        KeyBinding::new("cmd-k", OpenCommandCenter, Some("GitSpace")),
        KeyBinding::new("cmd-shift-k", GitCommands, Some("GitSpace")),
        KeyBinding::new("cmd-0", ToggleOverview, Some("GitSpace")),
        KeyBinding::new("cmd-b", ToggleSidebar, Some("GitSpace")),
        KeyBinding::new("cmd-p", GitFiles, Some("GitSpace")),
        KeyBinding::new("cmd-f", FindRepository, Some("GitSpace")),
        KeyBinding::new("cmd-shift-l", ChangeTheme, Some("GitSpace")),
        KeyBinding::new("cmd-t", NewWorkspaceTab, Some("GitSpace")),
        KeyBinding::new("cmd-w", CloseWorkspaceTab, Some("GitSpace")),
        KeyBinding::new("ctrl-tab", NextWorkspaceTab, Some("GitSpace")),
        KeyBinding::new("cmd-alt-right", NextWorkspaceTab, Some("GitSpace")),
        KeyBinding::new("ctrl-shift-tab", PrevWorkspaceTab, Some("GitSpace")),
        KeyBinding::new("cmd-alt-left", PrevWorkspaceTab, Some("GitSpace")),
        KeyBinding::new("cmd-1", SelectTab1, Some("GitSpace")),
        KeyBinding::new("cmd-2", SelectTab2, Some("GitSpace")),
        KeyBinding::new("cmd-3", SelectTab3, Some("GitSpace")),
        KeyBinding::new("cmd-4", SelectTab4, Some("GitSpace")),
        KeyBinding::new("cmd-5", SelectTab5, Some("GitSpace")),
        KeyBinding::new("cmd-6", SelectTab6, Some("GitSpace")),
        KeyBinding::new("cmd-7", SelectTab7, Some("GitSpace")),
        KeyBinding::new("cmd-8", SelectTab8, Some("GitSpace")),
        KeyBinding::new("cmd-9", SelectTab9, Some("GitSpace")),
        KeyBinding::new("cmd-,", OpenSettings, Some("GitSpace")),
        KeyBinding::new("cmd-e", DocToggleSplit, Some("GitSpace")),
        KeyBinding::new("cmd-shift-e", DocCycleMode, Some("GitSpace")),
        KeyBinding::new("cmd-s", DocSave, Some("GitSpace")),
        KeyBinding::new("cmd-n", DocNew, Some("GitSpace")),
        KeyBinding::new("cmd-[", DocNavBack, Some("GitSpace")),
        KeyBinding::new("cmd-]", DocNavForward, Some("GitSpace")),
        KeyBinding::new("cmd-q", QuitApp, Some("GitSpace")),
    ]);
}

/// 一级视图标识。每个工作区独立保留最后访问的视图而不互相销毁。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PrimaryView {
    /// 多仓空间总览卡片墙。
    Overview,
    /// 需求工作流（默认首页）。
    #[default]
    Work,
    /// 单仓 Git 客户端。
    Git,
    /// 本地任务、服务与流水线运维。
    Ops,
    /// 本区独立文档与受管源码编辑。
    Documents,
    /// 外部 AI MCP 授权与审计。
    Mcp,
    /// 应用与工作区设置。
    Settings,
}

impl PrimaryView {
    /// 映射到持久化字段名。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Work => "work",
            Self::Git => "git",
            Self::Ops => "ops",
            Self::Documents => "documents",
            Self::Mcp => "mcp",
            Self::Settings => "settings",
        }
    }

    /// 从持久化字段恢复视图；未知取值安全回退至需求首页。
    pub(super) fn from_str(raw: &str) -> Self {
        match raw {
            "overview" => Self::Overview,
            "git" => Self::Git,
            "ops" => Self::Ops,
            "documents" => Self::Documents,
            "mcp" => Self::Mcp,
            "settings" => Self::Settings,
            _ => Self::Work,
        }
    }

    /// 映射到左侧导轨下标。
    pub(super) fn index(self) -> usize {
        match self {
            Self::Overview => 0,
            Self::Work => 1,
            Self::Git => 2,
            Self::Ops => 3,
            Self::Documents => 4,
            Self::Mcp => 5,
            Self::Settings => 6,
        }
    }
}

/// 工作区会话向窗口壳层 `AppShell` 发出的轻量协调事件。
pub(super) enum WorkspaceEvent {
    /// 新工作区登记或重登记已发布，携带最新全局目录及该工作区会话。
    Registered(Session),
    /// 用户取消了新建登记引导页签。
    CancelOnboarding,
    /// 工作区的可持久化界面布局状态发生变更。
    UiStateChanged(WorkspaceKey, Box<WorkspaceUiState>),
    /// 暂存草稿已完成，通知壳层继续关闭对应标签或整个窗口。
    DraftSavedForClose {
        /// 发起暂存的工作区键。
        workspace: Option<WorkspaceKey>,
        /// 为 `true` 时关闭整个原生窗口，否则仅关闭该工作区标签。
        close_window: bool,
    },
    /// 关窗保存草稿弹窗被用户取消，通知壳层重置关窗状态。
    DraftCloseCancelled,
    /// 标题栏徽标或状态发生变化，需要刷新窗口顶栏。
    ChromeChanged,
    /// 打开或切换壳层原生右侧抽屉（活动中心、CI/CD 历史、服务器详情、远端运维工作台）。
    OpenRightDrawer(spatial::DrawerKind),
    /// 关闭当前壳层悬浮浮层或右侧抽屉（如历史记录点击后跳入战情视图）。
    CloseOverlay,
    /// 向壳层右上角统一信息胶囊推送一条非阻塞通知（替代所有应用内消息弹窗）。
    Notify {
        /// 通知级别。
        level: spatial::NotifyLevel,
        /// 简短标题。
        title: String,
        /// 完整正文。
        message: String,
        /// 可选跳转或复制动作。
        action: spatial::NotifyAction,
    },
    /// 全局策略文件（`global-policy.json`）已变更，通知其余打开的工作区标签即时同步。
    GlobalPolicyChanged,
    /// 全局应用偏好（`app-prefs.json`）已保存，通知其余已打开标签页重新加载。
    AppPrefsChanged,
}

/// 顶栏标签页显示用的轻量状态摘要。
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TabBadge {
    /// 是否存在在途读取任务。
    pub(super) loading: bool,
    /// 是否存在在途串行写操作。
    pub(super) writing: bool,
    /// 是否存在未保存表单或编辑状态。
    pub(super) dirty: bool,
    /// 当前工作区待人工审批的 MCP 请求数。
    pub(super) pending_approvals: usize,
}

/// 关闭标签或窗口前的保护检查结果。
#[derive(Clone, Debug, Default)]
pub(super) struct CloseGuards {
    /// 正在执行的串行写入描述。
    pub(super) writing: Option<&'static str>,
    /// 是否存在运行中的运维任务。
    pub(super) running_job: bool,
    /// 是否有未保存的需求表单。
    pub(super) unsaved_work: bool,
    /// 是否有未暂存的文档或源码编辑。
    pub(super) unsaved_docs: bool,
    /// 当前工作区开放中的 MCP 授权连接数。
    pub(super) mcp_servers: usize,
    /// 当前工作区待人工审批的 MCP 请求数。
    pub(super) pending_approvals: usize,
    /// 当前工作区由本机托管且仍在运行的服务/后台命令数。
    pub(super) owned_services: usize,
    /// 当前工作区打开的存活交互式 Shell 终端数。
    pub(super) open_shells: usize,
}

impl CloseGuards {
    /// 无写入、无草稿且无活跃协作时可直接关闭。
    pub(super) fn is_clean(&self) -> bool {
        self.writing.is_none()
            && !self.running_job
            && !self.unsaved_work
            && !self.unsaved_docs
            && self.mcp_servers == 0
            && self.pending_approvals == 0
            && self.owned_services == 0
            && self.open_shells == 0
    }

    /// 存在需先完成或明确确认的警告项。
    pub(super) fn has_hard_block(&self) -> bool {
        self.writing.is_some() || self.running_job
    }
}

/// 从 Git 受管工作树跳往需求工作流的动作类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkJumpKind {
    /// 打开对应需求详情。
    View,
    /// 打开对应需求验收与分轨提交。
    Delivery,
}

/// 跨视图跳转至指定需求与分工仓的待执行请求。
#[derive(Clone, Debug)]
pub(super) struct WorkJump {
    /// 目标需求 ID（可选，为空时仅切至需求首页）。
    pub(super) req_id: Option<String>,
    /// 目标分工仓相对路径（可选）。
    pub(super) repo: Option<String>,
    /// 目标子视图。
    pub(super) kind: WorkJumpKind,
}

/// 后台任务只能返回对应的会话、预览或待确认计划。
enum Outcome {
    Mcp(Box<mcp::Reply>),
    Ops(Box<ops::Reply>),
    Git(Box<git::Response>),
    Work(Box<work::Response>),
    Documents(Box<documents::Response>),
    Active(Session),
    Policy(Box<PolicyPlan>),
    Applied(Box<Audit>),
    Preview(Preview, BTreeSet<PathBuf>),
    Review(Box<RegistrationPlan>),
    Rule(usize, PathBuf, String),
    /// 附带桌面自身发出的刷新信号序号，防止自发自收二次刷新。
    WithSignal(Box<Outcome>, u64, &'static [&'static str]),
}

impl Outcome {
    /// 若后台写入已发出刷新信号，则将序号附加到返回值以便应用结果时推进水位。
    pub(super) fn with_signal(
        self,
        sig: io::Result<gitspace_workspace::WorkspaceRefreshSignal>,
        scopes: &'static [&'static str],
    ) -> Self {
        match sig {
            Ok(s) => Outcome::WithSignal(Box::new(self), s.seq, scopes),
            Err(_) => self,
        }
    }
}

/// 外部文件监听、刷新信号序号（按范围区分已收到与已应用）与窗口激活节流状态聚合。
struct WorkspaceWatchState {
    /// 非递归高信号锚点监听器（文档根为递归 `.md` 安全网监听）。
    watcher: Option<gitspace_workspace::WorkspaceAnchorWatcher>,
    /// 后台 500ms 防抖轮询任务句柄。
    task: Option<Task<()>>,
    /// 当前监听器实际绑定的文档库根路径（文档库打开或变更根路径后用于按需重绑）。
    watched_docs_root: Option<PathBuf>,
    /// 已读取摄入的最高外部信号序号（来自 `refresh-signal.json`）。
    last_signal_seq: u64,
    /// 各业务范围已收到的最高信号序号（`work` / `documents` / `git` / `ops`）。
    received_scope_seqs: BTreeMap<String, u64>,
    /// 各业务范围已成功应用至界面的最高信号序号。
    applied_scope_seqs: BTreeMap<String, u64>,
    /// 当前在途 `Lane::Work` 读取启动时快照的信号序号（防止吞掉并发 `N+1`）。
    in_flight_work_seq: u64,
    /// 本地 `work-drafts.json` 变更代次（与外部 `refresh-signal.json` 序号隔离，避免吞掉 MCP 事件）。
    pending_local_work_gen: u64,
    /// 已成功应用的本地 `work-drafts.json` 代次。
    applied_local_work_gen: u64,
    /// 当前在途 `Lane::Work` 读取启动时覆盖的本地代次。
    in_flight_local_work_gen: u64,
    /// 当前在途 `Lane::Documents` 读取启动时快照的信号序号（防止吞掉并发 `N+1`）。
    in_flight_doc_seq: u64,
    /// 失败重试退避状态 `(连续失败次数, 最早可重试时间)`，防止 500ms 无限重刷。
    retry_backoff: BTreeMap<String, (u32, std::time::Instant)>,
    /// 繁忙或弹窗期间暂存的 Git 仓库 HEAD/引用变更事件。
    pending_git_repos: BTreeSet<String>,
    /// 繁忙或弹窗期间暂存的仅 `.git/index` 变更仓库集合。
    pending_git_index_repos: BTreeSet<String>,
    /// 最近一次外部 Git 刷新信号携带的仓库提示（避免单仓信号清空全部非激活页签）。
    pending_git_repo_hint: Option<String>,
    /// 桌面自身发起 Git 写操作后的短暂自激抑制窗口。
    self_git_write_until: BTreeMap<String, std::time::Instant>,
    /// 桌面自身写入 `work-drafts.json` 后的短暂自激抑制窗口。
    self_work_draft_until: Option<std::time::Instant>,
    /// 桌面自身保存文档后的短暂自激抑制窗口。
    self_doc_write_until: Option<std::time::Instant>,
    /// 繁忙或弹窗期间暂存的配置变更标记。
    pending_config: bool,
    /// 繁忙、弹窗或编辑期间暂存的 `.md` 文档监听变更标记。
    pending_doc_watch: bool,
    /// 最近一次自动后台刷新 Git 快照的时刻（用于窗口激活节流）。
    last_git_auto_refresh: Option<std::time::Instant>,
    /// 后台 `WorkspaceAnchorWatcher::start` 是否正在异步初始化中。
    starting: bool,
    /// 监听器启动代次，用于丢弃切页/重绑前已失效的异步初始化结果。
    start_gen: u64,
    /// 已消费的 `DocumentWatch::event_seq` 水位（合并单轮询循环，避免双套递归扫描）。
    last_doc_watch_seq: u64,
    /// 窗口重新激活时触发轻量刷新核对的订阅句柄。
    window_activation: Option<Subscription>,
}

impl WorkspaceWatchState {
    const SCOPES: [&'static str; 4] = ["work", "documents", "git", "ops"];
    const MAX_AUTO_RETRIES: u32 = 4;

    fn new(initial_seq: u64) -> Self {
        let mut received = BTreeMap::new();
        let mut applied = BTreeMap::new();
        for scope in Self::SCOPES {
            received.insert(scope.to_owned(), initial_seq);
            applied.insert(scope.to_owned(), initial_seq);
        }
        Self {
            watcher: None,
            task: None,
            watched_docs_root: None,
            last_signal_seq: initial_seq,
            received_scope_seqs: received,
            applied_scope_seqs: applied,
            in_flight_work_seq: 0,
            pending_local_work_gen: 0,
            applied_local_work_gen: 0,
            in_flight_local_work_gen: 0,
            in_flight_doc_seq: 0,
            retry_backoff: BTreeMap::new(),
            pending_git_repos: BTreeSet::new(),
            pending_git_index_repos: BTreeSet::new(),
            pending_git_repo_hint: None,
            self_git_write_until: BTreeMap::new(),
            self_work_draft_until: None,
            self_doc_write_until: None,
            pending_config: false,
            pending_doc_watch: false,
            last_git_auto_refresh: None,
            starting: false,
            start_gen: 0,
            last_doc_watch_seq: 0,
            window_activation: None,
        }
    }

    fn received(&self, scope: &str) -> u64 {
        self.received_scope_seqs.get(scope).copied().unwrap_or(0)
    }

    fn applied(&self, scope: &str) -> u64 {
        self.applied_scope_seqs.get(scope).copied().unwrap_or(0)
    }

    fn pending(&self, scope: &str) -> bool {
        self.received(scope) > self.applied(scope)
    }

    fn bump_received(&mut self, scope: &str, seq: u64) {
        let entry = self
            .received_scope_seqs
            .entry(scope.to_owned())
            .or_insert(0);
        if seq > *entry {
            *entry = seq;
            self.retry_backoff.remove(scope);
        }
    }

    /// 供本地文件事件（如 `work-drafts.json`）独立递增待刷新代次，不与外部信号 `seq` 共用空间。
    fn mark_local_work_dirty(&mut self) {
        self.pending_local_work_gen = self.pending_local_work_gen.saturating_add(1);
        self.retry_backoff.remove("work");
    }

    /// 登记桌面自身发起的 Git 写操作，抑制 1.5s 内同一仓 Watcher 自写回声。
    pub(super) fn note_self_git_write(&mut self, repo_rel: &str) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        self.self_git_write_until.insert(repo_rel.to_owned(), until);
    }

    fn is_self_git_write(&mut self, repo_rel: &str) -> bool {
        let now = std::time::Instant::now();
        self.self_git_write_until.retain(|_, until| *until > now);
        self.self_git_write_until.contains_key(repo_rel)
    }

    /// 登记桌面自身写入 `work-drafts.json`，抑制 1.5s 内自身触发的全量 `read_work()`。
    pub(super) fn note_self_work_draft_write(&mut self) {
        self.self_work_draft_until =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(1500));
    }

    fn is_self_work_draft_write(&mut self) -> bool {
        if let Some(until) = self.self_work_draft_until {
            if std::time::Instant::now() < until {
                return true;
            }
            self.self_work_draft_until = None;
        }
        false
    }

    /// 登记桌面自身保存文档，抑制 1.5s 内重复触发二次全量刷新。
    pub(super) fn note_self_doc_write(&mut self) {
        self.self_doc_write_until =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(1500));
    }

    fn is_self_doc_write(&mut self) -> bool {
        if let Some(until) = self.self_doc_write_until {
            if std::time::Instant::now() < until {
                return true;
            }
            self.self_doc_write_until = None;
        }
        false
    }

    /// 推进桌面自身发出信号后的序号水位，防止自发自收二次刷新。
    pub(super) fn note_self_signal_seq(&mut self, seq: u64, scopes: &[&str]) {
        if seq > self.last_signal_seq {
            self.last_signal_seq = seq;
        }
        for scope in scopes {
            let entry = self
                .received_scope_seqs
                .entry((*scope).to_owned())
                .or_insert(0);
            if seq > *entry {
                *entry = seq;
            }
            let app = self
                .applied_scope_seqs
                .entry((*scope).to_owned())
                .or_insert(0);
            if seq > *app {
                *app = seq;
            }
        }
    }

    fn pending_work(&self) -> bool {
        self.pending("work") || self.pending_local_work_gen > self.applied_local_work_gen
    }

    fn mark_local_work_applied_up_to(&mut self, target_gen: u64) {
        if target_gen > self.applied_local_work_gen {
            self.applied_local_work_gen = target_gen;
        }
        if !self.pending_work() {
            self.retry_backoff.remove("work");
        }
    }

    /// 仅推进至本次读取启动时实际覆盖的序号，避免在途期间新到的 `N+1` 被吞掉。
    fn mark_applied_up_to(&mut self, scope: &str, target_seq: u64) {
        let entry = self.applied_scope_seqs.entry(scope.to_owned()).or_insert(0);
        if target_seq > *entry {
            *entry = target_seq;
        }
        self.retry_backoff.remove(scope);
    }

    fn record_retry_failure(&mut self, scope: &str) {
        let now = std::time::Instant::now();
        let entry = self
            .retry_backoff
            .entry(scope.to_owned())
            .or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        let secs = match entry.0 {
            1 => 2,
            2 => 5,
            3 => 15,
            _ => 30,
        };
        entry.1 = now + std::time::Duration::from_secs(secs);
    }

    fn can_retry_now(&self, scope: &str) -> bool {
        match self.retry_backoff.get(scope) {
            None => true,
            Some((tries, _)) if *tries >= Self::MAX_AUTO_RETRIES => false,
            Some((_, next_at)) => std::time::Instant::now() >= *next_at,
        }
    }
}

/// 按检出 `git_dir` 聚合的后台 AI 提交说明任务、风险自检任务与提交框草稿缓存。
#[derive(Default)]
struct CommitJobHub {
    /// 单调递增任务编号，防止旧异步结果覆盖或误删新任务状态。
    next_job_id: u64,
    /// 当前会话选择的临时 Agent ID（为空则使用全局默认 Agent）。
    selected_agent_id: Option<String>,
    /// 当前会话选择的提交说明模板。
    commit_template: gitspace_workspace::CommitTemplate,
    /// 正在运行或待回填的 AI 提交说明后台任务。
    jobs: BTreeMap<PathBuf, git::AiCommitJobState>,
    /// 决策 4A：按需触发的提交前已暂存 Diff 风险自检任务状态。
    risk_jobs: BTreeMap<PathBuf, git::RiskCheckJobState>,
    /// 提交说明草稿缓存 `(正文, 是否 amend)`，切换仓库或视图不丢失。
    drafts: BTreeMap<PathBuf, (String, bool)>,
}

impl CommitJobHub {
    /// 分配新的任务 ID。
    fn alloc_job_id(&mut self) -> u64 {
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        self.next_job_id
    }

    /// 取消并清空所有在途 AI 生成与自检任务（切工作区/销毁会话时调用）。
    fn cancel_all(&mut self) {
        for job in self.jobs.values() {
            if let git::AiCommitJobState::Running { cancel, .. } = job {
                cancel.cancel();
            }
        }
        for job in self.risk_jobs.values() {
            if let git::RiskCheckJobState::Running { cancel, .. } = job {
                cancel.cancel();
            }
        }
        self.jobs.clear();
        self.risk_jobs.clear();
    }
}

impl Drop for CommitJobHub {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

/// 单工作区独占的业务状态实体。跨工作区绝不共享可变缓存、搜索词、选区或审批队列。
pub(super) struct WorkspacePreview {
    registry: Result<LocalRegistry, String>,
    global_catalog: Catalog,
    session: Session,
    active_view: PrimaryView,
    tab_active: bool,
    inactive_since: Option<std::time::Instant>,
    onboarding: bool,
    pending_close_window: bool,
    limiter: Arc<ReadLimiter>,
    ws_limiter: Arc<ReadLimiter>,
    tasks: TaskHub,
    scan_handle: Option<LocalWorkspace>,
    git_cache: GitCache,
    ui_state: WorkspaceUiState,
    board: Option<work::Board>,
    board_rev: u64,
    shelf_seq: u64,
    board_shelf_seq: u64,
    desk_shelf_seq: u64,
    cached_shelf: Option<(
        gitspace_domain::WorkspaceKey,
        Arc<gitspace_workspace::Shelf>,
    )>,
    pending_restored_tabs: Vec<gitspace_domain::CheckoutIdentity>,
    pending_work_jump: Option<WorkJump>,
    pending_work_triage: bool,
    pending_doc_id: Option<String>,
    pending_doc_anchor: Option<String>,
    pending_new_doc: Option<(documents::EditorMode, String, PathBuf, &'static str)>,
    pending_cicd_view: Option<(
        ops::cicd::CicdViewMode,
        Option<ops::cicd::CicdConfigSection>,
    )>,
    ops: Option<ops::Ops>,
    ops_panes: Entity<ResizableState>,
    mcp: Option<mcp::Panel>,
    mcp_panes: Entity<ResizableState>,
    git_term_split: Entity<ResizableState>,
    servers: Vec<gitspace_workspace::mcp::Server>,
    console: ops::services::Console,
    bg_runs: Vec<bg_jobs::BackgroundRun>,
    bg_ticker: Option<Task<()>>,
    next_bg_run_id: u64,
    pending_bg_run: Option<u64>,
    board_summary_seq: u64,
    git_quick_cmds_seq: u64,
    annotations_save_lock: Arc<std::sync::Mutex<()>>,
    annotations_save_seq: u64,
    verification: Option<LocalWorkspace>,
    desk: Option<documents::Desk>,
    git: Option<git::GitPage>,
    policy: Option<policy::PolicyPage>,
    settings: Option<settings::SettingsPage>,
    receipt: Option<String>,
    pub(super) selection: Option<Selection>,
    pub(super) focus: FocusHandle,
    pub(super) pinned: Option<bool>,
    error: Option<String>,
    last_toasted_error: Option<String>,
    last_toasted_receipt: Option<String>,
    pub(super) dragging_commit_col: Option<(u8, f32, u16)>,
    pub(super) runtime: runtime::WorkspaceEventBus,
    watch: WorkspaceWatchState,
    commit_hub: CommitJobHub,
    pub(super) app_prefs: gitspace_workspace::AppPrefsConfig,
    pending_initial_mode: Option<(gitspace_domain::CheckoutIdentity, git::GitMode)>,
    ticket: u64,
    /// 需求面板内联保存/预填/版本记录的独立代次，避免无关写入打断并卡死 `inline_saving`。
    inline_op_seq: u64,
    loaded: bool,
}

impl EventEmitter<WorkspaceEvent> for WorkspacePreview {}

/// 将仓库相对路径格式化为界面显示名称；根仓库 `.` 映射为工作区目录名。
pub(super) fn format_repo_display(workspace_root: &Path, relative_path: &Path) -> String {
    let raw = relative_path.display().to_string();
    if raw.is_empty() || raw == "." {
        workspace_root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| workspace_root.display().to_string())
    } else {
        raw
    }
}

/// 将仓库相对路径格式化为短名称（取末段目录名）；根仓库 `.` 映射为工作区目录名。
pub(super) fn format_repo_short(workspace_root: &Path, relative_path: &Path) -> String {
    let raw = relative_path.display().to_string();
    if raw.is_empty() || raw == "." {
        format_repo_display(workspace_root, relative_path)
    } else {
        relative_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(raw)
    }
}

/// 将仓库相对路径格式化为悬停提示中的完整路径；根仓库 `.` 映射为工作区根目录完整路径。
pub(super) fn format_repo_full(workspace_root: &Path, relative_path: &Path) -> String {
    let raw = relative_path.display().to_string();
    if raw.is_empty() || raw == "." {
        workspace_root.display().to_string()
    } else {
        raw
    }
}

/// 将已保存的仓库相对路径键（如 `"."`）格式化为界面显示名称。
pub(super) fn format_repo_key_display(workspace_root: &Path, rel: &str) -> String {
    if rel.is_empty() || rel == "." {
        format_repo_display(workspace_root, Path::new("."))
    } else {
        rel.to_owned()
    }
}

impl WorkspacePreview {
    /// 当前工作区根目录路径（用于将根仓 `.` 映射为可读目录名）。
    pub(super) fn workspace_root_path(&self) -> Option<&Path> {
        self.session
            .profile
            .as_ref()
            .map(|p| p.workspace.root.path.as_path())
            .or_else(|| {
                self.selection
                    .as_ref()
                    .map(|s| s.snapshot.root.path.as_path())
            })
    }

    /// 仓库相对路径的界面显示名称（根仓库 `.` 显示为工作区目录名）。
    pub(super) fn repo_display_name(&self, relative_path: &Path) -> String {
        match self.workspace_root_path() {
            Some(root) => format_repo_display(root, relative_path),
            None => relative_path.display().to_string(),
        }
    }

    /// 仓库相对路径的短名称（页签用；根仓库 `.` 显示为工作区目录名）。
    pub(super) fn repo_short_name(&self, relative_path: &Path) -> String {
        match self.workspace_root_path() {
            Some(root) => format_repo_short(root, relative_path),
            None => relative_path.display().to_string(),
        }
    }

    /// 仓库相对路径的完整显示路径（悬停提示用；根仓库 `.` 显示工作区完整路径）。
    pub(super) fn repo_full_display(&self, relative_path: &Path) -> String {
        match self.workspace_root_path() {
            Some(root) => format_repo_full(root, relative_path),
            None => relative_path.display().to_string(),
        }
    }

    /// 为已核验的工作区创建独立会话，仅按需加载最后访问的一级视图。
    #[allow(clippy::too_many_arguments)]
    fn for_workspace(
        registry: LocalRegistry,
        catalog: Catalog,
        profile: Registration,
        ui_state: WorkspaceUiState,
        limiter: Arc<ReadLimiter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = profile.workspace.key;
        let last_refresh_seq = registry
            .load_refresh_signal(key)
            .ok()
            .flatten()
            .map_or(0, |s| s.seq);
        let scoped_catalog = catalog.scoped(key).unwrap_or_else(|_| Catalog {
            active: Some(key),
            workspaces: vec![profile.workspace.clone()],
        });
        let app_prefs = registry.load_app_prefs().unwrap_or_default();
        let default_commit_template = registry
            .load_ai_agents()
            .map(|c| c.default_commit_template)
            .unwrap_or_default();
        let active_view = if app_prefs.shell.startup_view_mode == "default_view" {
            PrimaryView::from_str(&ui_state.default_view)
        } else {
            PrimaryView::from_str(&ui_state.view)
        };
        let focus = cx.focus_handle();
        let ops_panes = cx.new(|_| ResizableState::default());
        let mcp_panes = cx.new(|_| ResizableState::default());
        let git_term_split = cx.new(|_| ResizableState::default());
        let ws_limiter = Arc::new(ReadLimiter::new(ui_state.read_concurrency));
        shortcuts::apply_workspace_shortcuts(&ui_state.custom_shortcuts, cx);
        let mut git_cache = GitCache::default();
        git_cache.set_budget_mb(ui_state.cache_budget_mb);
        let mut view = Self {
            registry: Ok(registry),
            global_catalog: catalog,
            session: Session {
                catalog: scoped_catalog,
                profile: Some(profile),
            },
            active_view,
            tab_active: true,
            inactive_since: None,
            onboarding: false,
            pending_close_window: false,
            limiter,
            ws_limiter,
            tasks: TaskHub::default(),
            scan_handle: None,
            git_cache,
            pinned: ui_state.pinned,
            ui_state,
            board: None,
            board_rev: 0,
            shelf_seq: 0,
            board_shelf_seq: 0,
            desk_shelf_seq: 0,
            cached_shelf: None,
            pending_restored_tabs: vec![],
            pending_work_jump: None,
            pending_work_triage: false,
            pending_doc_id: None,
            pending_doc_anchor: None,
            pending_new_doc: None,
            pending_cicd_view: None,
            ops: None,
            ops_panes,
            mcp: None,
            mcp_panes,
            git_term_split,
            servers: vec![],
            console: Default::default(),
            bg_runs: vec![],
            bg_ticker: None,
            next_bg_run_id: 1,
            pending_bg_run: None,
            board_summary_seq: 0,
            git_quick_cmds_seq: 0,
            annotations_save_lock: Arc::new(std::sync::Mutex::new(())),
            annotations_save_seq: 0,
            verification: None,
            desk: None,
            git: None,
            policy: None,
            settings: None,
            receipt: None,
            selection: None,
            focus,
            error: None,
            last_toasted_error: None,
            last_toasted_receipt: None,
            dragging_commit_col: None,
            runtime: runtime::WorkspaceEventBus::default(),
            watch: WorkspaceWatchState::new(last_refresh_seq),
            commit_hub: {
                let mut hub = CommitJobHub::default();
                hub.commit_template = default_commit_template;
                hub
            },
            app_prefs,
            pending_initial_mode: None,
            ticket: 0,
            inline_op_seq: 0,
            loaded: true,
        };
        if view.app_prefs.shell.auto_restore_bg_sessions
            && !view.ui_state.saved_bg_sessions.is_empty()
        {
            cx.spawn_in(window, async move |owner, cx| {
                let _ = owner.update_in(cx, |this, w, cx| {
                    this.restore_all_saved_bg_sessions(w, cx);
                });
            })
            .detach();
        }
        view.focus_if_active(window, cx);
        view.ensure_anchor_watcher(window, cx);
        view.watch.window_activation =
            Some(cx.observe_window_activation(window, |v, window, cx| {
                v.on_window_activated(window, cx);
            }));
        // 仅按需恢复当前激活的一级视图，绝不在启动或切区时全量预读所有模块。
        match active_view {
            PrimaryView::Overview => {}
            PrimaryView::Work => view.read_work(false, window, cx),
            PrimaryView::Git => view.restore_or_pick_git(window, cx),
            PrimaryView::Ops => view.open_ops(window, cx),
            PrimaryView::Documents => view.open_documents(window, cx),
            PrimaryView::Mcp => view.open_mcp(window, cx),
            PrimaryView::Settings => view.open_settings(window, cx),
        }
        if !view.ui_state.saved_bg_sessions.is_empty() {
            let count = view.ui_state.saved_bg_sessions.len();
            let weak = cx.weak_entity();
            window.defer(cx, move |_, cx| {
                let _ = weak.update(cx, |_, cx| {
                    cx.emit(WorkspaceEvent::Notify {
                        level: spatial::NotifyLevel::Info,
                        title: "可恢复上次运行的服务与终端".into(),
                        message: format!(
                            "检测到 {count} 项上次退出前保存的后台服务或交互终端，可前往「运维 → 服务与终端」一键恢复。"
                        ),
                        action: spatial::NotifyAction::OpenOpsServices,
                    });
                });
            });
        }
        view
    }

    /// 创建临时的目录扫描与勾选登记引导会话。确认前不写入任何工作区数据。
    fn for_onboarding(
        registry: LocalRegistry,
        catalog: Catalog,
        limiter: Arc<ReadLimiter>,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let ops_panes = cx.new(|_| ResizableState::default());
        let mcp_panes = cx.new(|_| ResizableState::default());
        let git_term_split = cx.new(|_| ResizableState::default());
        let app_prefs = registry.load_app_prefs().unwrap_or_default();
        let mut view = Self {
            registry: Ok(registry),
            global_catalog: catalog.clone(),
            session: Session {
                catalog,
                profile: None,
            },
            active_view: PrimaryView::Work,
            tab_active: true,
            inactive_since: None,
            onboarding: true,
            pending_close_window: false,
            limiter,
            ws_limiter: Arc::new(ReadLimiter::new(3)),
            tasks: TaskHub::default(),
            scan_handle: None,
            git_cache: GitCache::default(),
            ui_state: WorkspaceUiState::default(),
            board: None,
            board_rev: 0,
            shelf_seq: 0,
            board_shelf_seq: 0,
            desk_shelf_seq: 0,
            cached_shelf: None,
            pending_restored_tabs: vec![],
            pending_work_jump: None,
            pending_work_triage: false,
            pending_doc_id: None,
            pending_doc_anchor: None,
            pending_new_doc: None,
            pending_cicd_view: None,
            ops: None,
            ops_panes,
            mcp: None,
            mcp_panes,
            git_term_split,
            servers: vec![],
            console: Default::default(),
            bg_runs: vec![],
            bg_ticker: None,
            next_bg_run_id: 1,
            pending_bg_run: None,
            board_summary_seq: 0,
            git_quick_cmds_seq: 0,
            annotations_save_lock: Arc::new(std::sync::Mutex::new(())),
            annotations_save_seq: 0,
            verification: None,
            desk: None,
            git: None,
            policy: None,
            settings: None,
            receipt: None,
            selection: None,
            focus,
            pinned: None,
            error: None,
            last_toasted_error: None,
            last_toasted_receipt: None,
            dragging_commit_col: None,
            runtime: runtime::WorkspaceEventBus::default(),
            watch: WorkspaceWatchState::new(0),
            commit_hub: CommitJobHub::default(),
            app_prefs,
            pending_initial_mode: None,
            ticket: 0,
            inline_op_seq: 0,
            loaded: true,
        };
        view.focus_if_active(window, cx);
        view.scan(root, window, cx);
        view
    }

    /// 返回本会话绑定的工作区键。
    pub(super) fn workspace_key(&self) -> Option<WorkspaceKey> {
        self.session.profile.as_ref().map(|p| p.workspace.key)
    }

    /// 返回本会话绑定的登记引用（含快照版本与目录身份）。
    pub(super) fn workspace_ref(&self) -> Option<&WorkspaceRef> {
        self.session.profile.as_ref().map(|p| &p.workspace)
    }

    /// 获取绑定到当前工作区快照版本的受限登记句柄。切到其他标签页不会使此句柄失效。
    pub(super) fn workspace_db(&self) -> Result<LocalRegistry, String> {
        let Some(profile) = &self.session.profile else {
            return Err("请先完成工作区登记".into());
        };
        self.registry
            .as_ref()
            .map(|db| db.scoped(profile.workspace.clone()))
            .map_err(Clone::clone)
    }

    /// 当另一个标签页完成登记或重登记时同步只读目录清单，保持本标签自己的活动投影不变。
    pub(super) fn sync_catalog(&mut self, catalog: Catalog) {
        self.global_catalog = catalog.clone();
        if let Some(key) = self.workspace_key() {
            if let Ok(scoped) = catalog.scoped(key) {
                self.session.catalog = scoped;
            }
        } else {
            self.session.catalog = catalog;
        }
    }

    /// 若本标签处于后台超过 `max_idle`，回收可重建的重缓存（保留草稿、页签与滚动位置）。
    pub(super) fn trim_inactive_caches_if_stale(&mut self, max_idle: std::time::Duration) {
        if self.tab_active {
            return;
        }
        let stale = self
            .inactive_since
            .is_some_and(|since| since.elapsed() >= max_idle);
        if !stale {
            return;
        }
        self.git_cache.clear_all();
        if let Some(p) = &mut self.git {
            p.trim_inactive_tabs();
        }
        if let Some(d) = &mut self.desk {
            d.trim_render_caches();
        }
        // 避免重复回收；下次重新切回并再次切出时重新计时。
        self.inactive_since = None;
    }

    /// 更新本标签是否当前可见；恢复可见时还原焦点并刷新壳层状态。
    pub(super) fn set_tab_active(
        &mut self,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_active == active {
            if active {
                window.focus(&self.focus, cx);
            }
            return;
        }
        self.tab_active = active;
        if active {
            self.inactive_since = None;
            window.focus(&self.focus, cx);
            // 若此前休眠释放了 DocumentWatch，恢复标签时在后台重新挂载并复位事件水位。
            if let Some(vault) = self
                .desk
                .as_ref()
                .filter(|d| d.opened.watcher.is_none())
                .map(|d| d.opened.vault.clone())
            {
                let ticket = self.ticket;
                let task = cx.background_spawn(async move { vault.watch().ok() });
                cx.spawn_in(window, async move |owner, cx| {
                    let watcher = task.await;
                    let _ = cx.update(|w, cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if v.ticket == ticket
                                && v.tab_active
                                && let Some(d) = &mut v.desk
                                && d.opened.watcher.is_none()
                            {
                                d.opened.watcher = watcher.map(Arc::new);
                                v.watch.last_doc_watch_seq =
                                    d.opened.watcher.as_ref().map_or(0, |wt| wt.event_seq());
                                v.rebind_anchor_watcher_if_docs_changed(w, cx);
                            }
                        });
                    });
                })
                .detach();
            }
            self.ensure_anchor_watcher(window, cx);
            let _ = self.ingest_external_refresh_signal(cx);
            self.flush_pending_refreshes(window, cx);
            if self.active_view == PrimaryView::Git
                && let Some(page) = &mut self.git
            {
                let show_sign =
                    git::diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style)
                        .show_sign();
                let syntax_on = self.ui_state.git_syntax_highlight;
                let tab_width = self.ui_state.git_tab_width;
                page.reflow(show_sign, syntax_on, tab_width, window, cx);
            }
        } else {
            self.inactive_since = Some(std::time::Instant::now());
            // 休眠标签页释放全部文件监听与轮询任务，避免后台空转占用 FSEvents 句柄。
            self.watch.watcher = None;
            self.watch.task = None;
            self.watch.starting = false;
            self.watch.start_gen = self.watch.start_gen.wrapping_add(1);
            if let Some(d) = &mut self.desk {
                d.opened.watcher = None;
            }
        }
        cx.notify();
    }

    /// 计算当前应当监听的文档根路径（当 `DocumentWatch` 已启用递归监听时返回 `None` 避免重复挂载）。
    fn desired_docs_root(&self) -> Option<PathBuf> {
        if self
            .desk
            .as_ref()
            .is_some_and(|d| d.opened.watcher.is_some())
        {
            return None;
        }
        let ws_root = &self.session.profile.as_ref()?.workspace.root.path;
        self.desk
            .as_ref()
            .map(documents::Desk::vault_root)
            .or_else(|| {
                self.board
                    .as_ref()
                    .map(|b| b.vault_root_path().to_path_buf())
            })
            .or_else(|| {
                let k = ws_root.join("knowledge");
                k.is_dir().then_some(k)
            })
    }

    /// 文档库首次打开或变更根路径后重绑递归 `.md` 安全网监听器。
    pub(super) fn rebind_anchor_watcher_if_docs_changed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab_active || self.onboarding {
            return;
        }
        let want = self.desired_docs_root();
        if want != self.watch.watched_docs_root {
            self.watch.watcher = None;
            self.watch.task = None;
            self.watch.starting = false;
            self.watch.start_gen = self.watch.start_gen.wrapping_add(1);
            self.ensure_anchor_watcher(window, cx);
        }
    }

    /// 从磁盘重新同步全局策略与当前工作区生效审批状态（供跨标签页广播与 `policy-head.json` 监听复用）。
    pub(super) fn sync_global_policy_from_disk(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(key), Ok(db)) = (self.workspace_key(), self.workspace_db()) else {
            return;
        };
        let wf_mode_pair = match db.effective_workflow_mode(key) {
            Ok(pair) => pair,
            Err(e) => (
                gitspace_domain::policy::WorkflowMode::Lite,
                format!("策略异常：{e}"),
            ),
        };
        let approval_pair = match db.effective_manual_project_approval(key) {
            Ok(pair) => pair,
            Err(e) => (true, format!("策略异常（已保护）：{e}")),
        };
        let cmd_policy_pair = match db.effective_ops_command_policy(key, ".") {
            Ok(pair) => pair,
            Err(e) => (
                gitspace_domain::jobs::CommandPolicy::Strict,
                format!("策略异常：{e}"),
            ),
        };
        let cmd_act_pair = match db.effective_ops_require_command_activation(key) {
            Ok(pair) => pair,
            Err(e) => (true, format!("策略异常（已保护）：{e}")),
        };
        if let Some(b) = &mut self.board {
            b.set_workflow_mode(wf_mode_pair.0, wf_mode_pair.1.clone());
            b.set_approval_policy(approval_pair.0, approval_pair.1.clone());
        }
        let had_settings = self.settings.is_some();
        if let Some(s) = &mut self.settings {
            match db.load_global_policy_layer_with_fingerprint() {
                Ok((layer, fp)) => {
                    s.global_policy_baseline = layer.clone();
                    s.global_policy = layer;
                    s.global_policy_fp = Some(fp);
                    s.global_policy_error = None;
                }
                Err(e) => {
                    s.global_policy_error = Some(e.to_string());
                }
            }
            s.effective_workflow_mode = wf_mode_pair;
            s.effective_manual_approval = approval_pair;
            s.effective_ops_command_policy = cmd_policy_pair;
            s.effective_ops_require_activation = cmd_act_pair;
        }
        if had_settings {
            self.refresh_settings_preview(window, cx);
        }
        cx.notify();
    }

    /// 为当前可见工作区在后台异步启动高信号非递归锚点监听与 500ms 防抖轮询。
    fn ensure_anchor_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tab_active || self.onboarding {
            return;
        }
        let Some(profile) = &self.session.profile else {
            return;
        };
        if (self.watch.watcher.is_some() && self.watch.task.is_some()) || self.watch.starting {
            return;
        }
        let expected_ws = profile.workspace.key;
        let ws_root = &profile.workspace.root.path;
        let repos: Vec<(String, PathBuf)> = profile
            .repositories
            .iter()
            .map(|co| {
                (
                    co.relative_path.display().to_string(),
                    ws_root.join(&co.relative_path),
                )
            })
            .collect();
        let docs_root = self.desired_docs_root();
        let cfg_dir = ws_root.join(".gitspace");
        let db_opt = self.workspace_db().ok();
        let ws_key = self.workspace_key();
        self.watch.starting = true;
        self.watch.start_gen = self.watch.start_gen.wrapping_add(1);
        let start_gen = self.watch.start_gen;
        let task = cx.spawn_in(window, async move |this, cx| {
            let docs_bg = docs_root.clone();
            let started = cx
                .background_executor()
                .spawn(async move {
                    let cfg_opt = cfg_dir.is_dir().then_some(cfg_dir.as_path());
                    let signal_dir = db_opt
                        .zip(ws_key)
                        .and_then(|(db, k)| db.workspace_data_dir(k).ok());
                    gitspace_workspace::WorkspaceAnchorWatcher::start(
                        &repos,
                        docs_bg.as_deref(),
                        cfg_opt,
                        signal_dir.as_deref(),
                    )
                })
                .await;
            let bound = cx
                .update(|_, cx| {
                    this.update(cx, |v, _| {
                        if v.watch.start_gen != start_gen {
                            return false;
                        }
                        v.watch.starting = false;
                        if !v.tab_active || v.onboarding || v.workspace_key() != Some(expected_ws) {
                            return false;
                        }
                        match started {
                            Ok(w) => {
                                v.watch.watched_docs_root = docs_root;
                                v.watch.watcher = Some(w);
                                true
                            }
                            Err(_) => false,
                        }
                    })
                    .unwrap_or(false)
                })
                .unwrap_or(false);
            if !bound {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let cont = cx
                    .update(|window, cx| {
                        this.update(cx, |v, cx| {
                            if !v.tab_active || v.watch.start_gen != start_gen {
                                if v.watch.start_gen == start_gen {
                                    v.watch.watcher = None;
                                }
                                return false;
                            }
                            // 始终先摄入防抖信号再判断是否繁忙/弹窗/编辑，绝不丢弃事件。
                            if let Some(signals) = v.watch.watcher.as_ref().and_then(|wt| {
                                wt.take_debounced(std::time::Duration::from_millis(250))
                            }) {
                                if signals.refresh_signaled {
                                    let _ = v.ingest_external_refresh_signal(cx);
                                }
                                if signals.work_meta_changed && !v.watch.is_self_work_draft_write()
                                {
                                    v.watch.mark_local_work_dirty();
                                }
                                if signals.policy_changed {
                                    v.watch.pending_config = true;
                                    v.sync_global_policy_from_disk(window, cx);
                                }
                                for rel in signals.git_repos {
                                    if !v.watch.is_self_git_write(&rel) {
                                        v.watch.pending_git_repos.insert(rel);
                                    }
                                }
                                for rel in signals.git_index_repos {
                                    if !v.watch.is_self_git_write(&rel) {
                                        v.watch.pending_git_index_repos.insert(rel);
                                    }
                                }
                                if signals.docs_changed && !v.watch.is_self_doc_write() {
                                    v.watch.pending_doc_watch = true;
                                }
                                if signals.config_changed {
                                    v.watch.pending_config = true;
                                }
                            }
                            // 统一消费 DocumentWatch 增量事件水位，避免与独立轮询循环重复扫描。
                            if let Some(seq) = v
                                .desk
                                .as_ref()
                                .and_then(|d| d.opened.watcher.as_ref())
                                .map(|w| w.event_seq())
                                && seq > v.watch.last_doc_watch_seq
                            {
                                v.watch.last_doc_watch_seq = seq;
                                v.watch.pending_doc_watch = true;
                            }
                            v.flush_pending_refreshes(window, cx);
                            true
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !cont {
                    break;
                }
            }
        });
        self.watch.task = Some(task);
    }

    /// 仅摄入外部工具（如 MCP）写入的 `refresh-signal.json` 至待刷新状态，不提前标记为已应用。
    pub(super) fn ingest_external_refresh_signal(&mut self, cx: &mut Context<Self>) -> bool {
        let (Ok(db), Some(ws_key)) = (self.workspace_db(), self.workspace_key()) else {
            return false;
        };
        let Ok(Some(sig)) = db.load_refresh_signal(ws_key) else {
            return false;
        };
        let prev_seq = self.watch.last_signal_seq;
        if sig.seq <= prev_seq {
            return false;
        }
        let mut new_paths: Vec<String> = if !sig.recent_paths.is_empty() {
            sig.recent_paths
                .iter()
                .filter(|ev| ev.seq > prev_seq)
                .map(|ev| ev.path.clone())
                .collect()
        } else {
            sig.paths.clone()
        };
        new_paths.sort();
        new_paths.dedup();

        let mut touches_docs = false;
        if !sig.scope_seqs.is_empty() {
            for (scope, &seq) in &sig.scope_seqs {
                if seq <= prev_seq {
                    continue;
                }
                if scope == "all" {
                    for s in WorkspaceWatchState::SCOPES {
                        self.watch.bump_received(s, seq);
                    }
                    touches_docs = true;
                } else if WorkspaceWatchState::SCOPES.contains(&scope.as_str()) {
                    self.watch.bump_received(scope, seq);
                    if scope == "documents" {
                        touches_docs = true;
                    }
                    if scope == "git" {
                        self.watch.pending_git_repo_hint = sig.repo.clone();
                    }
                }
            }
        } else {
            for scope in &sig.scopes {
                if scope == "all" {
                    for s in WorkspaceWatchState::SCOPES {
                        self.watch.bump_received(s, sig.seq);
                    }
                    touches_docs = true;
                } else if WorkspaceWatchState::SCOPES.contains(&scope.as_str()) {
                    self.watch.bump_received(scope, sig.seq);
                    if scope == "documents" {
                        touches_docs = true;
                    }
                    if scope == "git" {
                        self.watch.pending_git_repo_hint = sig.repo.clone();
                    }
                }
            }
        }
        if touches_docs
            && !new_paths.is_empty()
            && let Some(desk) = &mut self.desk
            && desk.flag_disk_changed_for_paths(&new_paths)
        {
            cx.notify();
        }
        self.watch.last_signal_seq = sig.seq;
        true
    }

    /// 补偿调度尚未应用的刷新范围；繁忙、弹窗或处于对应编辑态时保留待处理状态，失败按退避节奏重试。
    pub(super) fn flush_pending_refreshes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tab_active || self.onboarding || self.busy() || window.has_active_dialog(cx) {
            return;
        }
        let doc_watch = self.watch.pending_doc_watch;
        let mut doc_watch_handled_work = true;
        let mut doc_watch_handled_docs = true;

        if self.watch.pending_work() {
            if self.editing_work() || !self.watch.can_retry_now("work") {
                doc_watch_handled_work = false;
            } else if self.board.is_some() || self.active_view == PrimaryView::Overview {
                self.read_work(false, window, cx);
            } else {
                doc_watch_handled_work = false;
            }
        }

        if self.watch.pending("documents") || doc_watch {
            if self.has_active_doc_editor() || !self.watch.can_retry_now("documents") {
                doc_watch_handled_docs = false;
            } else if self.desk.is_some() {
                let has_incremental_watcher = self
                    .desk
                    .as_ref()
                    .is_some_and(|d| d.opened.watcher.is_some());
                // 有增量监听时优先增量刷新，仅无监听器时才退回全量扫库。
                let full = !has_incremental_watcher;
                self.refresh_documents(full, false, window, cx);
            }
        }

        if doc_watch && doc_watch_handled_work && doc_watch_handled_docs {
            self.watch.pending_doc_watch = false;
        }

        if !self.watch.pending_git_index_repos.is_empty() {
            let idx_repos = std::mem::take(&mut self.watch.pending_git_index_repos);
            let active_matches = self.git.as_ref().is_some_and(|page| {
                idx_repos.iter().any(|hint| {
                    git::checkout_matches_hint(&page.snapshot.checkout, hint)
                        || self.session.profile.as_ref().is_some_and(|prof| {
                            prof.repositories.iter().any(|repo| {
                                repo.repo.common.path == page.snapshot.checkout.repo.common.path
                                    && repo.relative_path.display().to_string() == *hint
                            })
                        })
                })
            });
            if active_matches {
                self.refresh_active_git_background(window, cx);
            }
        }

        if self.watch.pending("git") || !self.watch.pending_git_repos.is_empty() {
            let git_target_seq = self.watch.received("git");
            let repos = std::mem::take(&mut self.watch.pending_git_repos);
            for rel in repos {
                self.dispatch_domain_event(
                    runtime::DomainEvent::GitHeadChanged { repo_rel: rel },
                    window,
                    cx,
                );
            }
            if self.watch.pending("git") {
                let repo_hint = self.watch.pending_git_repo_hint.take();
                self.dispatch_domain_event(
                    runtime::DomainEvent::ExternalRefreshSignaled {
                        seq: git_target_seq,
                        scopes: vec!["git".into()],
                        repo_hint,
                    },
                    window,
                    cx,
                );
                self.watch.mark_applied_up_to("git", git_target_seq);
            }
        }

        if self.watch.pending("ops") {
            let ops_target_seq = self.watch.received("ops");
            let ops_active = self.ops.is_some() && self.active_view == PrimaryView::Ops;
            let git_changes = self.git.as_ref().is_some_and(git::GitPage::is_changes_mode);
            if ops_active {
                self.open_ops(window, cx);
            }
            if git_changes {
                self.reload_git_quick_commands(cx);
            }
            if ops_active || self.ops.is_none() {
                self.watch.mark_applied_up_to("ops", ops_target_seq);
            }
        }

        if std::mem::take(&mut self.watch.pending_config) {
            self.dispatch_domain_event(runtime::DomainEvent::ConfigUpdated, window, cx);
        }
    }

    /// 统一经工作区事件总线更新读投影并执行跨视图反应计划（Mediator）。
    pub(super) fn dispatch_domain_event(
        &mut self,
        event: runtime::DomainEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_external = matches!(event, runtime::DomainEvent::ExternalRefreshSignaled { .. });
        let reactions = self.runtime.publish_and_plan(event);
        if let Some(hint_opt) = reactions.refresh_active_git.as_ref() {
            let active_matches = self
                .git
                .as_ref()
                .is_some_and(|page| match hint_opt.as_deref() {
                    None => true,
                    Some(hint) => {
                        if git::checkout_matches_hint(&page.snapshot.checkout, hint) {
                            return true;
                        }
                        let cur_common = &page.snapshot.checkout.repo.common.path;
                        self.session.profile.as_ref().is_some_and(|prof| {
                            prof.repositories.iter().any(|repo| {
                                &repo.repo.common.path == cur_common
                                    && repo.relative_path.display().to_string() == hint
                            })
                        })
                    }
                });
            if is_external && let Some(inv_opt) = reactions.invalidate_git_repo.as_ref() {
                self.invalidate_inactive_git_tabs(inv_opt.as_deref());
            }
            if active_matches {
                self.refresh_active_git_background(window, cx);
            } else if !is_external && let Some(inv_opt) = reactions.invalidate_git_repo.as_ref() {
                self.invalidate_inactive_git_tabs(inv_opt.as_deref());
            }
        } else if let Some(inv_opt) = reactions.invalidate_git_repo.as_ref() {
            self.invalidate_inactive_git_tabs(inv_opt.as_deref());
        }
        if reactions.refresh_work && self.board.is_some() && !self.editing_work() {
            self.read_work(false, window, cx);
        }
        if reactions.refresh_documents && self.desk.is_some() && !self.has_active_doc_editor() {
            self.refresh_documents(true, false, window, cx);
        }
        if reactions.refresh_ops
            && self.ops.is_some()
            && self.active_view == PrimaryView::Ops
            && !self.busy()
        {
            self.open_ops(window, cx);
        }
        if reactions.refresh_ops && self.git.as_ref().is_some_and(git::GitPage::is_changes_mode) {
            self.reload_git_quick_commands(cx);
        }
        if reactions.notify_view {
            cx.notify();
        }
    }

    /// 窗口重新切回前台时消费刷新信号；若当前处于 Git 视图且超过节流窗口，则静默核对最新变更。
    fn on_window_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || !self.tab_active
            || self.onboarding
            || window.has_active_dialog(cx)
        {
            return;
        }
        let refreshed_by_signal = self.ingest_external_refresh_signal(cx);
        self.flush_pending_refreshes(window, cx);
        if !refreshed_by_signal
            && self.active_view == PrimaryView::Git
            && self.git.is_some()
            && !self.busy()
            && self
                .watch
                .last_git_auto_refresh
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(1500))
        {
            self.refresh_active_git_background(window, cx);
        }
    }

    /// 将最新 Git 快照同步至事件总线与读投影。
    pub(super) fn publish_git_projection(
        &mut self,
        snapshot: &gitspace_domain::history::History,
        status: &gitspace_domain::history::Status,
    ) {
        let repo_rel = snapshot.checkout.relative_path.display().to_string();
        let branch = crate::repositories::head(&snapshot.head);
        let dirty_count = status.changes.len();
        let (last_short, last_subject) = snapshot
            .commits
            .first()
            .map(|c| (Some(c.oid.short().to_owned()), Some(c.subject.clone())))
            .unwrap_or((None, None));
        let ops_wt_count = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.choices.get(&repo_rel).map(|c| c.checkouts.len()))
            .unwrap_or(1);
        let wt_count = snapshot.occupied.len().saturating_add(1).max(ops_wt_count);
        let (ahead, behind) = status
            .ahead_behind
            .map(|(a, b)| {
                (
                    usize::try_from(a).unwrap_or(usize::MAX),
                    usize::try_from(b).unwrap_or(usize::MAX),
                )
            })
            .unwrap_or((0, 0));
        self.runtime.sync_repo_snapshot(
            repo_rel.clone(),
            branch,
            dirty_count,
            ahead,
            behind,
            last_short,
            last_subject,
            wt_count,
        );
        self.runtime
            .publish(runtime::DomainEvent::GitWorkingTreeChanged {
                repo_rel,
                dirty_count,
            });
    }

    /// 将最新后台命令/终端数量同步至事件总线。
    pub(super) fn publish_bg_projection(&mut self) {
        let running_count = self.running_bg_count();
        let open_shells = self.open_shell_count();
        self.runtime.publish(runtime::DomainEvent::BgJobChanged {
            running_count,
            open_shells,
        });
    }

    /// 仅在当前工作区标签可见且处于指定一级视图时才允许后台轮询继续拉取。
    pub(super) fn is_active_view(&self, view: PrimaryView) -> bool {
        self.tab_active && self.active_view == view
    }

    /// 仅在本标签页当前可见时转移键盘焦点，避免后台响应抢夺焦点。
    pub(super) fn focus_if_active(&self, window: &mut Window, cx: &mut App) {
        if self.tab_active {
            window.focus(&self.focus, cx);
        }
    }

    /// 是否允许顶栏显示「取消扫描 / 取消预览」动作。
    pub(super) fn can_cancel_overlay(&self) -> bool {
        self.is_scanning() || ((self.selection.is_some() || self.policy.is_some()) && !self.busy())
    }

    /// 是否存在详情面板停靠开关（非分栏视图切换右侧活动抽屉）。
    pub(super) fn has_details_panel(&self) -> bool {
        true
    }

    /// 统计当前工作区待人工审批的 MCP 请求数量。
    pub(super) fn pending_approvals_count(&self) -> usize {
        let Some(key) = self.workspace_key() else {
            return 0;
        };
        self.servers
            .iter()
            .filter(|s| s.scope().workspace == key)
            .map(|s| s.pending().len())
            .sum()
    }

    /// 返回顶栏标签渲染用的轻量状态摘要。
    pub(super) fn tab_badge(&self) -> TabBadge {
        TabBadge {
            loading: self.tasks.any_loading(),
            writing: self.tasks.is_writing(),
            dirty: self.editing(),
            pending_approvals: self.pending_approvals_count(),
        }
    }

    /// 汇总本工作区关闭标签或关闭窗口前需要保护的活跃状态。
    pub(super) fn close_guards(&self) -> CloseGuards {
        let key = self.workspace_key();
        let mcp_servers = key
            .map(|k| {
                self.servers
                    .iter()
                    .filter(|s| s.scope().workspace == k)
                    .count()
            })
            .unwrap_or(0);
        let owned_services =
            self.ops.as_ref().map(|o| o.owned_count()).unwrap_or(0) + self.running_bg_count();
        let open_shells = self.open_shell_count();
        CloseGuards {
            writing: self.tasks.write_label(),
            running_job: self
                .ops
                .as_ref()
                .is_some_and(|o| o.running.is_some() || o.cicd.running),
            unsaved_work: self.editing_work() && self.board.as_ref().is_some_and(|b| b.has_form()),
            unsaved_docs: self.desk.is_some() && self.editing() && !self.editing_work(),
            mcp_servers,
            pending_approvals: self.pending_approvals_count(),
            owned_services,
            open_shells,
        }
    }

    /// 关闭标签前主动取消仍在运行的 CI/CD 任务，防止遗留后台线程与子进程。
    pub(super) fn cancel_cicd_if_running(&mut self) {
        if let Some(ops) = &mut self.ops
            && let Some(flag) = &ops.cicd.cancel
        {
            flag.store(true, std::sync::atomic::Ordering::Release);
            ops.cicd.cancelling = true;
        }
    }

    /// 由壳层在确认关闭前发起草稿暂存。`close_window` 区分关闭整个窗口还是仅关闭本标签。
    pub(super) fn save_drafts_for_close(
        &mut self,
        close_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_close_window = close_window;
        if self.editing_work() && self.board.as_ref().is_some_and(|b| b.has_form()) {
            self.save_work_draft(true, window, cx);
        } else if self.desk.is_some() && self.editing() {
            self.keep_drafts(true, window, cx);
        } else {
            self.finish_saved_close(true, window, cx);
        }
    }

    /// 暂存完成后的统一收尾回调，不再直接销毁原生窗口。
    pub(super) fn finish_saved_close(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if close {
            let close_window = self.pending_close_window;
            self.pending_close_window = false;
            cx.emit(WorkspaceEvent::DraftSavedForClose {
                workspace: self.workspace_key(),
                close_window,
            });
        } else {
            self.focus_if_active(window, cx);
        }
    }

    /// 用户取消关窗保存确认窗时清除待关闭标记并通知壳层复位。
    pub(super) fn notify_window_close_cancelled(&mut self, cx: &mut Context<Self>) {
        self.pending_close_window = false;
        cx.emit(WorkspaceEvent::DraftCloseCancelled);
    }

    /// 更新当前一级视图并持久化至本区 `ui-state.json`。
    pub(super) fn set_active_view(&mut self, view: PrimaryView, cx: &mut Context<Self>) {
        if self.active_view != view {
            self.active_view = view;
            self.persist_ui_state(cx);
        }
    }

    /// 持久化全局应用偏好并即时同步至当前打开的文档工作台、Git 差异与终端偏好（严禁使用受限工作区句柄）。
    pub(super) fn save_app_prefs(
        &mut self,
        mut next: gitspace_workspace::AppPrefsConfig,
        cx: &mut Context<Self>,
    ) {
        next.normalize();
        let db = match self.registry.as_ref() {
            Ok(db) => db.clone(),
            Err(e) => {
                self.error = Some(format!("保存全局应用偏好失败 · {e}"));
                cx.notify();
                return;
            }
        };
        if let Err(e) = db.save_app_prefs(&next) {
            self.error = Some(format!("保存全局应用偏好失败 · {e}"));
            cx.notify();
            return;
        }
        if let Some(desk) = &mut self.desk {
            desk.autosave_enabled = next.documents.autosave_enabled;
            desk.autosave_delay_secs = next.documents.autosave_delay_secs;
        }
        if let Some(git) = &mut self.git {
            git.detail
                .patch
                .set_context_lines(next.git.diff_context_lines);
        }
        self.app_prefs = next;
        cx.emit(WorkspaceEvent::AppPrefsChanged);
        cx.notify();
    }

    /// 收到其他工作区标签页广播后从磁盘刷新本标签内存中的全局应用偏好。
    pub(super) fn sync_app_prefs_from_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = self.registry.as_ref() else {
            return;
        };
        let Ok(next) = db.load_app_prefs() else {
            return;
        };
        if let Some(desk) = &mut self.desk {
            desk.autosave_enabled = next.documents.autosave_enabled;
            desk.autosave_delay_secs = next.documents.autosave_delay_secs;
        }
        if let Some(git) = &mut self.git {
            git.detail
                .patch
                .set_context_lines(next.git.diff_context_lines);
        }
        self.app_prefs = next.clone();
        self.sync_terminal_pref_inputs(&next.terminal, w, cx);
        cx.notify();
    }

    /// 将当前布局与 Git 页签选择发往壳层异步落盘。
    pub(super) fn persist_ui_state(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        self.ui_state.schema_version = 1;
        self.ui_state.view = self.active_view.as_str().into();
        self.ui_state.pinned = self.pinned;
        if let Some(page) = &self.git {
            page.save_ui_prefs(&mut self.ui_state);
        }
        cx.emit(WorkspaceEvent::UiStateChanged(
            key,
            Box::new(self.ui_state.clone()),
        ));
    }

    /// 跳转到当前工作区 MCP 视图，供顶栏待审批角标复用。
    pub(super) fn open_mcp_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_view(PrimaryView::Mcp.index(), window, cx);
    }

    /// 在指定资源通道启动可取消、可去重的只读后台任务。
    fn run_read(
        &mut self,
        lane: Lane,
        message: &'static str,
        dedup: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(LocalRegistry, CancelToken) -> io::Result<Outcome> + Send + 'static,
    ) {
        let db = match self.workspace_db() {
            Ok(db) => db,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        let expected = self.workspace_ref().cloned();
        let Some((epoch, cancel)) = self.tasks.begin_read(lane, message, dedup) else {
            return;
        };
        let limiter = self.limiter.clone();
        let ws_limiter = self.ws_limiter.clone();
        let high_priority = self.tab_active;
        let bg_cancel = cancel.clone();
        let task = cx.background_spawn(async move {
            let _ws_permit = ws_limiter.acquire_async(high_priority, &bg_cancel).await?;
            let _permit = limiter.acquire_async(high_priority, &bg_cancel).await?;
            work(db, bg_cancel)
        });
        cx.emit(WorkspaceEvent::ChromeChanged);
        cx.notify();
        let handle = cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    let (applied, should_rerun) = view.tasks.finish_read_with_rerun(lane, epoch);
                    if !applied {
                        return;
                    }
                    if view.workspace_ref() != expected.as_ref() {
                        return;
                    }
                    if let Err(e) = &result
                        && e.kind() == io::ErrorKind::Interrupted
                    {
                        cx.emit(WorkspaceEvent::ChromeChanged);
                        cx.notify();
                        return;
                    }
                    if result.is_err() {
                        match lane {
                            Lane::Work => {
                                view.watch.in_flight_work_seq = 0;
                                view.watch.in_flight_local_work_gen = 0;
                                view.watch.record_retry_failure("work");
                            }
                            Lane::Documents => {
                                view.watch.in_flight_doc_seq = 0;
                                view.watch.record_retry_failure("documents");
                            }
                            _ => {}
                        }
                    }
                    view.apply_outcome(message, result, window, cx);
                    if should_rerun {
                        view.flush_pending_refreshes(window, cx);
                    }
                    cx.emit(WorkspaceEvent::ChromeChanged);
                    cx.notify();
                })
            });
        });
        self.tasks.attach_read_task(lane, epoch, handle);
    }

    /// 串行启动绑定到当前工作区受限句柄的写操作。切换标签页或视图不会中止写入。
    fn run_write(
        &mut self,
        message: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(LocalRegistry) -> io::Result<Outcome> + Send + 'static,
    ) {
        let db = match self.workspace_db() {
            Ok(db) => db,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        let expected = self.workspace_ref().cloned();
        let Some(id) = self.tasks.begin_write(message) else {
            return;
        };
        self.ticket += 1;
        self.tasks.invalidate_read_lane(Lane::Work);
        self.tasks.invalidate_read_lane(Lane::Documents);
        self.error = None;
        self.receipt = None;
        cx.emit(WorkspaceEvent::ChromeChanged);
        cx.notify();
        let task = cx.background_spawn(async move { work(db) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    if !view.tasks.finish_write(id) {
                        return;
                    }
                    view.verification = None;
                    if let Some(p) = &mut view.ops {
                        p.running = None;
                    }
                    if view.workspace_ref() != expected.as_ref() {
                        return;
                    }
                    view.tasks.invalidate_read_lane(Lane::Work);
                    view.tasks.invalidate_read_lane(Lane::Documents);
                    view.apply_outcome(message, result, window, cx);
                    let _ = view.ingest_external_refresh_signal(cx);
                    view.flush_pending_refreshes(window, cx);
                    cx.emit(WorkspaceEvent::ChromeChanged);
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 仅供目录扫描、规则原文预览与确认登记使用全局未受限句柄。
    fn run_global(
        &mut self,
        message: &'static str,
        scan: Option<LocalWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(LocalRegistry) -> io::Result<Outcome> + Send + 'static,
    ) {
        let db = match &self.registry {
            Ok(db) => db.clone(),
            Err(err) => {
                self.error = Some(err.clone());
                cx.notify();
                return;
            }
        };
        let Some(id) = self.tasks.begin_write(message) else {
            return;
        };
        self.ticket += 1;
        self.scan_handle = scan;
        self.error = None;
        self.receipt = None;
        cx.emit(WorkspaceEvent::ChromeChanged);
        cx.notify();
        let task = cx.background_spawn(async move { work(db) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    if !view.tasks.finish_write(id) {
                        return;
                    }
                    view.scan_handle = None;
                    view.apply_outcome(message, result, window, cx);
                    cx.emit(WorkspaceEvent::ChromeChanged);
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 按物理仓库（`common_dir`）启动串行写操作：同仓互斥，不同仓库可并发执行。
    fn run_repo_write(
        &mut self,
        checkout: &gitspace_domain::CheckoutIdentity,
        message: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(LocalRegistry) -> io::Result<Outcome> + Send + 'static,
    ) {
        let db = match self.workspace_db() {
            Ok(db) => db,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        let expected = self.workspace_ref().cloned();
        let common_dir = checkout.repo.common.path.clone();
        let Some(id) = self.tasks.begin_repo_write(common_dir.clone(), message) else {
            return;
        };
        self.ticket += 1;
        self.error = None;
        self.receipt = None;
        cx.emit(WorkspaceEvent::ChromeChanged);
        cx.notify();
        let task = cx.background_spawn(async move { work(db) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    if !view.tasks.finish_repo_write(&common_dir, id) {
                        return;
                    }
                    if !view.tasks.is_writing() {
                        view.verification = None;
                    }
                    if view.workspace_ref() != expected.as_ref() {
                        return;
                    }
                    view.apply_outcome(message, result, window, cx);
                    cx.emit(WorkspaceEvent::ChromeChanged);
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 兼容各业务子模块既有的写操作调度入口，自动路由至当前工作区受限句柄。
    fn run(
        &mut self,
        message: &'static str,
        scan: Option<LocalWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(LocalRegistry) -> io::Result<Outcome> + Send + 'static,
    ) {
        if scan.is_some() {
            self.run_global(message, scan, window, cx, work);
        } else {
            self.run_write(message, window, cx, work);
        }
    }

    /// 统一分发后台返回结果。
    fn apply_outcome(
        &mut self,
        message: &'static str,
        result: io::Result<Outcome>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = match result {
            Ok(Outcome::WithSignal(inner, seq, scopes)) => {
                self.watch.note_self_signal_seq(seq, scopes);
                Ok(*inner)
            }
            other => other,
        };
        match result {
            Ok(Outcome::Mcp(reply)) => self.show_mcp(*reply, window, cx),
            Ok(Outcome::Ops(response)) => self.show_ops(*response, window, cx),
            Ok(Outcome::Git(response)) => self.show_git(*response, window, cx),
            Ok(Outcome::Work(response)) => self.show_work(*response, window, cx),
            Ok(Outcome::Documents(response)) => self.show_documents(*response, window, cx),
            Ok(Outcome::Active(session)) => {
                // 登记确认后同步通知窗口壳层更新全局目录、推广标签并刷新其他标签。
                self.tasks.cancel_all_reads();
                self.commit_hub.cancel_all();
                self.pending_initial_mode = None;
                self.git_cache.clear_all();
                self.loaded = true;
                self.onboarding = false;
                self.selection = None;
                self.policy = None;
                self.pinned = self.ui_state.pinned;
                self.global_catalog = session.catalog.clone();
                self.session = Session {
                    catalog: session
                        .profile
                        .as_ref()
                        .and_then(|p| session.catalog.scoped(p.workspace.key).ok())
                        .unwrap_or_else(|| session.catalog.clone()),
                    profile: session.profile.clone(),
                };
                self.active_view = PrimaryView::Work;
                if self.watch.window_activation.is_none() {
                    self.watch.window_activation =
                        Some(cx.observe_window_activation(window, |v, window, cx| {
                            v.on_window_activated(window, cx);
                        }));
                }
                self.ensure_anchor_watcher(window, cx);
                cx.emit(WorkspaceEvent::Registered(session));
                self.focus_if_active(window, cx);
                self.read_work(false, window, cx);
            }
            Ok(Outcome::Preview(snapshot, previous)) => {
                self.policy = None;
                self.selection = Some(Selection::new(snapshot, previous, window, cx));
                self.pinned = None;
                self.focus_if_active(window, cx);
            }
            Ok(Outcome::Policy(plan)) => {
                self.show_policy(*plan, window, cx);
            }
            Ok(Outcome::Applied(audit)) => {
                self.policy = None;
                self.pinned = None;
                self.receipt = Some(format!(
                    "策略已启用 · 影响 {} 仓 · 审计 {} · 未执行 Git 或安装",
                    audit.affected, audit.operation
                ));
                if let Some(key) = self.workspace_key()
                    && let Ok(db) = self.workspace_db()
                {
                    let pol = match db.load_active_policy_checked(key) {
                        Ok(pol) => pol,
                        Err(e) => {
                            self.error = Some(format!("读取生效策略失败：{e}"));
                            cx.notify();
                            return;
                        }
                    };
                    if let Some(g) = &mut self.git {
                        let rel = g.query.checkout.relative_path.display().to_string();
                        let global = db.load_global_policy_layer().ok();
                        g.generated_files =
                            gitspace_domain::policy::resolved_generated_files_with_global(
                                &pol,
                                global.as_ref(),
                                &rel,
                            );
                        g.changes.bump_cache();
                    }
                    let approval_pair = match db.effective_manual_project_approval(key) {
                        Ok(pair) => pair,
                        Err(e) => (true, format!("策略异常（已保护）：{e}")),
                    };
                    let cmd_policy_pair = match db.effective_ops_command_policy(key, ".") {
                        Ok(pair) => pair,
                        Err(e) => (
                            gitspace_domain::jobs::CommandPolicy::Strict,
                            format!("策略异常：{e}"),
                        ),
                    };
                    let cmd_act_pair = match db.effective_ops_require_command_activation(key) {
                        Ok(pair) => pair,
                        Err(e) => (true, format!("策略异常（已保护）：{e}")),
                    };
                    if let Some(s) = &mut self.settings {
                        s.policy_baseline = Some(pol.clone());
                        s.policy = pol;
                        match db.load_global_policy_layer_with_fingerprint() {
                            Ok((layer, fp)) => {
                                s.global_policy_baseline = layer.clone();
                                s.global_policy = layer;
                                s.global_policy_fp = Some(fp);
                                s.global_policy_error = None;
                            }
                            Err(e) => {
                                s.global_policy_error = Some(e.to_string());
                            }
                        }
                        s.effective_manual_approval = approval_pair.clone();
                        s.effective_ops_command_policy = cmd_policy_pair;
                        s.effective_ops_require_activation = cmd_act_pair;
                    }
                    if let Some(b) = &mut self.board {
                        b.set_approval_policy(approval_pair.0, approval_pair.1);
                    }
                }
                self.invalidate_ops_cache(window, cx);
                self.focus_if_active(window, cx);
                self.flush_pending_refreshes(window, cx);
            }
            Ok(Outcome::Review(plan)) => self.review(*plan, window, cx),
            Ok(Outcome::Rule(row, path, text)) => {
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|s| s.current == Some(row))
                {
                    let text = SharedString::from(text);
                    window.open_dialog(cx, move |dialog, _, cx| {
                        dialog
                            .w(px(690.))
                            .title("规则原文 · 只读")
                            .child(shell::field(0, "来源", path.display().to_string(), cx))
                            .child(
                                div()
                                    .id("rule-text")
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(290.))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .whitespace_normal()
                                    .text_sm()
                                    .child(text.clone()),
                            )
                    });
                }
            }
            Ok(Outcome::WithSignal(..)) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => self.error = Some(format!("{message}失败 · {e}")),
        }
    }

    /// 首次扫描全不勾选，原区仅恢复与磁盘身份完全符合的仓。
    pub(super) fn scan(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = &self.registry else { return };
        let catalog = self.global_catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run_global("扫描目录", Some(reader.clone()), window, cx, move |db| {
            let mut snapshot = preview_workspace(&reader, &root)
                .map_err(|e| io::Error::new(e.kind(), format!("{} · {e}", root.display())))?;
            let previous = reconcile_candidates(&db, &catalog, &mut snapshot)?;
            Ok(Outcome::Preview(snapshot, previous))
        });
    }

    /// 同一命令既用于首页核对登记，也用于重新取得当前视图的新快照。
    pub(super) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy() && !window.has_active_dialog(cx) && self.change_panel().is_some() {
            return self.reload_changes(window, cx);
        }
        if self.busy() || self.editing_work() || window.has_active_dialog(cx) {
            return;
        }
        if let Some(page) = &self.policy {
            self.load_policy(page.plan.source(), window, cx);
            return;
        }
        if let Some(selection) = &self.selection {
            self.scan(selection.snapshot.root.path.clone(), window, cx);
            return;
        }
        match self.active_view {
            PrimaryView::Overview => {
                if let Some(profile) = &self.session.profile {
                    self.scan(profile.workspace.root.path.clone(), window, cx);
                }
            }
            PrimaryView::Mcp => self.open_mcp(window, cx),
            PrimaryView::Ops => self.open_ops(window, cx),
            PrimaryView::Git => {
                if let Some(page) = &self.git {
                    let query = page.query.for_refresh();
                    self.open_git(query, window, cx);
                } else {
                    self.restore_or_pick_git(window, cx);
                }
            }
            PrimaryView::Documents => {
                if self.desk.is_some() {
                    self.refresh_documents(true, false, window, cx);
                } else {
                    self.open_documents(window, cx);
                }
            }
            PrimaryView::Settings => self.open_settings(window, cx),
            PrimaryView::Work => {
                if self.board.is_some() {
                    self.read_work(false, window, cx);
                } else if let Some(profile) = &self.session.profile {
                    self.scan(profile.workspace.root.path.clone(), window, cx);
                }
            }
        }
    }

    /// 白名单原文按用户操作读取，切换行后不展示旧内容。
    pub(super) fn show_rule(
        &mut self,
        row: usize,
        rule: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selection) = &self.selection else {
            return;
        };
        let snapshot = selection.snapshot.clone();
        let catalog = self.session.catalog.clone();
        self.run_global("读取规则", None, window, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let (path, text) = preview_rule(&reader, &snapshot, row, rule)?;
            Ok(Outcome::Rule(row, path, text))
        });
    }

    /// 只读生成待确认清单；跨区冲突在用户确认前显示。
    pub(super) fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = &self.selection else {
            return;
        };
        let snapshot = selection.snapshot.clone();
        let selected = selection.checked.clone();
        let catalog = self.global_catalog.clone();
        self.run_global("核对登记范围", None, window, cx, move |db| {
            prepare_registration(&db, &catalog, &snapshot, &selected)
                .map(|p| Outcome::Review(Box::new(p)))
        });
    }

    /// 原生组件弹窗只接受明确点击；关闭、取消和重复事件都不会发布。
    fn review(&self, plan: RegistrationPlan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = &self.selection else {
            return;
        };
        let target = plan.proposed();
        let root = target.workspace.root.path.display().to_string();
        let paths = target.paths();
        let added: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        let removed: Vec<String> = selection
            .previous
            .difference(&paths)
            .map(|p| p.display().to_string())
            .collect();
        let count = paths.len();
        let pending = Rc::new(RefCell::new(Some(plan)));
        let view = cx.weak_entity();
        let request = self.ticket;
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            let pending = pending.clone();
            let back = Button::new("edit-selection")
                .small()
                .label("返回核对")
                .on_click(|_, window, cx| window.close_dialog(cx));
            let save = Button::new("confirm-registration")
                .small()
                .primary()
                .label(format!("确认登记 {count} 仓"))
                .on_click(move |_, window, cx| {
                    let Some(plan) = pending.borrow_mut().take() else {
                        return;
                    };
                    window.close_dialog(cx);
                    let _ = view.update(cx, |this, cx| {
                        if this.ticket == request {
                            this.confirm(plan, window, cx);
                        }
                    });
                });
            let mut list_inner = v_flex().w_full().min_w_0().p_1().gap(px(2.));
            for (i, path) in added.iter().enumerate() {
                list_inner = list_inner.child(
                    h_flex()
                        .flex_shrink_0()
                        .px_2()
                        .h(px(28.))
                        .gap_2()
                        .items_center()
                        .rounded(px(5.))
                        .child(
                            shell::icon("folder-git-2")
                                .size(px(14.))
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(path.clone()),
                        )
                        .child(shell::badge("登记", shell::Tone::Success, cx))
                        .id(("reg-add", i)),
                );
            }
            for (i, path) in removed.iter().enumerate() {
                list_inner = list_inner.child(
                    h_flex()
                        .flex_shrink_0()
                        .px_2()
                        .h(px(28.))
                        .gap_2()
                        .items_center()
                        .rounded(px(5.))
                        .child(
                            shell::icon("folder-minus")
                                .size(px(14.))
                                .text_color(cx.theme().danger),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(path.clone()),
                        )
                        .child(shell::badge("移出", shell::Tone::Danger, cx))
                        .id(("reg-del", i)),
                );
            }
            let list = div()
                .id("confirmed-paths")
                .w_full()
                .max_h(px(260.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(list_inner);
            let content = v_flex()
                .gap_2()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(cx.theme().muted.opacity(0.4))
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .truncate()
                        .child(root.clone()),
                )
                .child(
                    div()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().background)
                        .child(list),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("仅保存工作区登记清单，不修改仓库代码或 Git 状态。"),
                );
            dialog
                .width(px(520.))
                .title("确认保存工作区")
                .child(content)
                .footer(DialogFooter::new().child(back).child(save))
        });
    }

    /// 唯一登记写入口，复用原始扫描用例复核用户批准的内容。
    fn confirm(&mut self, plan: RegistrationPlan, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = &self.registry else { return };
        let reader = LocalWorkspace::new(db.clone(), self.session.catalog.clone());
        self.run_global("复核并保存登记", None, window, cx, move |db| {
            confirm_registration(&db, &reader, plan).map(Outcome::Active)
        });
    }

    /// 取消扫描或退回需求首页，保留已加载的其他一级视图缓存以避免重复扫描。
    pub(super) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy()
            && let Some(board) = &mut self.board
            && (board.changes.take().is_some() || board.review.take().is_some())
        {
            board.delivery_error = None;
            self.error = None;
            self.focus_if_active(window, cx);
            self.flush_pending_refreshes(window, cx);
            cx.notify();
            return;
        }
        if self.editing() {
            return;
        }
        if let Some(reader) = self.scan_handle.take() {
            reader.cancel();
            self.tasks.cancel_all_reads();
            self.error = None;
            if self.onboarding && self.selection.is_none() {
                cx.emit(WorkspaceEvent::CancelOnboarding);
            }
            cx.emit(WorkspaceEvent::ChromeChanged);
            cx.notify();
            return;
        }
        if self.onboarding {
            cx.emit(WorkspaceEvent::CancelOnboarding);
            return;
        }
        if self.selection.take().is_some() || self.policy.take().is_some() {
            self.pinned = self.ui_state.pinned;
            self.error = None;
            self.focus_if_active(window, cx);
            if self.board.is_none() && self.active_view == PrimaryView::Work {
                self.read_work(false, window, cx);
            }
            self.flush_pending_refreshes(window, cx);
            cx.notify();
            return;
        }
        if self.active_view != PrimaryView::Work {
            self.set_active_view(PrimaryView::Work, cx);
            self.error = None;
            self.focus_if_active(window, cx);
            if self.board.is_none() {
                self.read_work(false, window, cx);
            }
            cx.notify();
        }
    }

    /// 窄屏优先收起详情。用户明确停靠时保留列表实体。
    pub(super) fn docked(&self, window: &Window) -> bool {
        self.pinned
            .unwrap_or_else(|| window.viewport_size().width >= px(1100.))
    }

    /// 按钮和键盘统一切换详情；非分栏视图呼出右侧活动中心抽屉，绝不出现空点无效。
    pub(super) fn toggle_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_none()
            && self.policy.is_none()
            && matches!(
                self.active_view,
                PrimaryView::Overview | PrimaryView::Ops | PrimaryView::Mcp | PrimaryView::Settings
            )
        {
            cx.emit(WorkspaceEvent::OpenRightDrawer(
                spatial::DrawerKind::Activity,
            ));
            return;
        }
        if let Some(p) = &mut self.git {
            p.restore_columns();
        }
        self.pinned = Some(!self.docked(window));
        self.persist_ui_state(cx);
        cx.notify();
    }
}

impl WorkspacePreview {
    /// 返回当前生效的页面根字重（供 `AppShell::render` 实时读取）。
    pub(super) fn current_ui_font_weight(cx: &App) -> FontWeight {
        crate::ui::prefs::ui_font_weight(cx)
    }

    /// 将内置主题预设、字体/字号、文字清晰度与字重应用至全局主题与当前窗口根 `rem`（统一实色无毛玻璃）。
    pub(super) fn apply_appearance(
        cfg: &gitspace_workspace::AppearanceConfig,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let clean = cfg.normalized();
        crate::ui::prefs::set_ui_font_medium(clean.ui_font_weight == "medium", cx);
        crate::ui::prefs::set_backdrop_intensity(&clean.backdrop_intensity, cx);
        crate::ui::prefs::set_show_theme_ornaments(clean.show_theme_ornaments, cx);
        shell::set_island_width(&clean.island_width, cx);
        shell::set_capsule_style(
            &clean.capsule_shape,
            &clean.capsule_color,
            &clean.capsule_custom_hex,
            &clean.capsule_surface,
            clean.capsule_duration_secs,
            cx,
        );
        // `Theme::change` 与 `Theme::update` 会在内部重建 Base 投影并刷新全部窗口。
        crate::themes::apply_theme_preset(
            &clean.theme_preset,
            &clean.text_clarity,
            &clean.ui_font_family,
            clean.ui_font_size,
            &clean.code_font_family,
            clean.code_font_size,
            None,
            cx,
        );
        if let Some(w) = window {
            let rem = px(16.0 * (clean.ui_font_size as f32 / 13.0));
            w.set_rem_size(rem);
            w.set_background_appearance(WindowBackgroundAppearance::Opaque);
            if let Some(root) = w.root::<gpui_kit::base::Root>().flatten() {
                root.update(cx, |root, cx| {
                    root.style().background = None;
                    cx.notify();
                });
            }
        }
        cx.refresh_windows();
    }

    /// 切换并持久化指定内置主题预设，立即在全部工作区生效（后台序列化落盘并丢弃过期写入）。
    pub(super) fn select_theme_preset(preset_id: &str, window: Option<&mut Window>, cx: &mut App) {
        static APPEARANCE_SAVE_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        static APPEARANCE_SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        let mut cfg = LocalRegistry::for_user()
            .ok()
            .and_then(|db| db.load_appearance().ok())
            .unwrap_or_default();
        cfg.theme_preset = crate::themes::find_preset(preset_id, cx).id.clone();
        if let Ok(db) = LocalRegistry::for_user() {
            let seq = APPEARANCE_SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let cfg_bg = cfg.clone();
            cx.background_spawn(async move {
                let Ok(_guard) = APPEARANCE_SAVE_LOCK.lock() else {
                    return;
                };
                if APPEARANCE_SAVE_SEQ.load(std::sync::atomic::Ordering::SeqCst) != seq {
                    return;
                }
                if let Err(e) = db.save_appearance(&cfg_bg) {
                    eprintln!("[gitspace] 保存主题外观配置失败 · {e}");
                }
            })
            .detach();
        }
        Self::apply_appearance(&cfg, window, cx);
    }

    /// 读取已持久化的全局外观与字体配置并重新应用。
    pub(super) fn reapply_persisted_appearance(window: Option<&mut Window>, cx: &mut App) {
        let cfg = LocalRegistry::for_user()
            .ok()
            .and_then(|db| db.load_appearance().ok())
            .unwrap_or_default();
        Self::apply_appearance(&cfg, window, cx);
    }

    /// 快速切换当前主题配对的浅色 / 深色主题（`⌘⇧L`），不重建工作区。
    pub(super) fn theme(window: &mut Window, cx: &mut App) {
        let next_id =
            crate::themes::paired_opposite(crate::themes::active_preset_id(cx), cx).to_owned();
        Self::select_theme_preset(&next_id, Some(window), cx);
    }

    /// 是否正在执行目录扫描。
    pub(super) fn is_scanning(&self) -> bool {
        self.scan_handle.is_some()
    }

    /// 判断焦点是否位于主视图或非输入型子列表/详情面板，安全分发方向键导航而不劫持 `InputState`。
    fn pane_navigation_focused(&self, window: &Window) -> bool {
        if self.focus.is_focused(window) {
            return true;
        }
        match self.active_view {
            PrimaryView::Git => self.git.as_ref().is_some_and(|p| {
                p.layout.refs_focus.is_focused(window)
                    || p.layout.list_focus.is_focused(window)
                    || p.layout.detail_focus.is_focused(window)
            }),
            PrimaryView::Work => self
                .board
                .as_ref()
                .is_some_and(|b| b.list_focus.is_focused(window)),
            PrimaryView::Documents => self
                .desk
                .as_ref()
                .is_some_and(|d| d.list_focus.is_focused(window)),
            _ => false,
        }
    }

    /// 指定读取通道是否正在加载。
    fn is_loading(&self, lane: Lane) -> bool {
        self.tasks.is_loading(lane)
    }

    /// 仅在存在串行写操作或扫描时返回忙碌，避免普通只读查询锁死整个窗口交互。
    pub(super) fn busy(&self) -> bool {
        self.tasks.is_writing()
    }

    /// 仅在全局写入或当前激活 Git 检出所属物理仓存在写操作时返回忙碌，避免慢仓阻塞他仓。
    pub(super) fn git_busy(&self) -> bool {
        match &self.git {
            Some(p) => self
                .tasks
                .is_writing_repo(&p.query.checkout.repo.common.path),
            None => self.tasks.is_writing_global(),
        }
    }

    /// 供命令面板和全局快捷键定位当前页面的搜索框（变更视图下 `⌘F` 打开差异内查找）。
    pub(super) fn focus_current_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_some() {
            self.focus_search(window, cx);
            return;
        }
        match self.active_view {
            PrimaryView::Git => {
                if let Some(page) = &self.git
                    && page.in_history()
                {
                    page.focus_search(window, cx);
                } else if self.git.is_some() {
                    self.open_diff_find(window, cx);
                }
            }
            PrimaryView::Documents => {
                if let Some(desk) = &self.desk {
                    desk.focus_search(window, cx);
                }
            }
            PrimaryView::Overview | PrimaryView::Settings => {}
            PrimaryView::Work => {
                if let Some(board) = &self.board
                    && self.policy.is_none()
                {
                    board.focus_search(window, cx);
                }
            }
            PrimaryView::Ops | PrimaryView::Mcp => {}
        }
    }

    /// 触发当前激活视图的 Git 命令面板或文件定位面板。
    pub(super) fn trigger_git_palette(
        &mut self,
        files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_view == PrimaryView::Git {
            self.git_palette(files, window, cx);
        } else if files && self.active_view == PrimaryView::Documents {
            self.open_doc_switcher(window, cx);
        }
    }

    /// 切换多仓空间总览卡片墙（`⌘0`），再次触发返回需求视图。
    pub(super) fn toggle_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = if self.active_view == PrimaryView::Overview {
            PrimaryView::Work.index()
        } else {
            PrimaryView::Overview.index()
        };
        self.navigate_view(next, window, cx);
    }

    /// 收起或展开当前视图的主侧栏（`⌘B`）：Git 切引用栏，CI/CD 切编排态/战情态。
    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_view {
            PrimaryView::Git => {
                let docked = self.docked(window);
                if let Some(p) = &mut self.git {
                    let showing = p.layout.show_refs(window, docked);
                    p.layout.focus_diff = false;
                    p.layout.refs = Some(!showing);
                    self.persist_ui_state(cx);
                    cx.notify();
                }
            }
            PrimaryView::Documents => {
                self.toggle_doc_sidebar(cx);
            }
            PrimaryView::Ops => {
                if let Some(o) = &mut self.ops
                    && o.mode == ops::Mode::Pipelines
                {
                    match o.cicd.view_mode {
                        ops::cicd::CicdViewMode::Studio => {
                            o.cicd.inspector_collapsed = !o.cicd.inspector_collapsed;
                        }
                        ops::cicd::CicdViewMode::WarRoom => {
                            o.cicd.view_mode = ops::cicd::CicdViewMode::Studio;
                        }
                        ops::cicd::CicdViewMode::Config => {}
                    }
                    cx.notify();
                }
            }
            PrimaryView::Work => {
                if let Some(b) = &mut self.board {
                    b.sidebar_collapsed = !b.sidebar_collapsed;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// 将状态栏变更的错误/成功回执桥接到右上角统一通知胶囊（去重，零弹窗）。
    fn sync_feedback_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.error != self.last_toasted_error {
            self.last_toasted_error = self.error.clone();
            if let Some(err) = self.error.clone() {
                let weak = cx.weak_entity();
                window.defer(cx, move |_, cx| {
                    let _ = weak.update(cx, |_, cx| {
                        cx.emit(WorkspaceEvent::Notify {
                            level: spatial::NotifyLevel::Error,
                            title: "操作失败".into(),
                            message: err.clone(),
                            action: spatial::NotifyAction::None,
                        });
                    });
                });
            }
        }
        if self.receipt != self.last_toasted_receipt {
            self.last_toasted_receipt = self.receipt.clone();
            if let Some(msg) = self.receipt.clone() {
                let weak = cx.weak_entity();
                window.defer(cx, move |_, cx| {
                    let _ = weak.update(cx, |_, cx| {
                        cx.emit(WorkspaceEvent::Notify {
                            level: spatial::NotifyLevel::Success,
                            title: "操作完成".into(),
                            message: msg.clone(),
                            action: spatial::NotifyAction::None,
                        });
                    });
                });
            }
        }
    }

    /// 未登记时引导选区，已登记时只显示本区真实需求及草稿。
    fn home(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(profile) = &self.session.profile else {
            return shell::panel(cx)
                .flex_1()
                .child(shell::toolbar(cx).child(shell::title("需求工作流")))
                .child(shell::empty(
                    "folder-open",
                    "选择客户目录",
                    "只读扫描根目录和直属子目录，勾选后再确认登记。",
                    cx,
                ))
                .into_any_element();
        };
        if let Some(board) = &self.board {
            return self.work_body(board, window, cx);
        }
        let root = &profile.workspace.root.path;
        let count = profile.repositories.len();
        let loading_work = self.is_loading(Lane::Work);
        let mut body = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_2()
            .child(
                shell::panel(cx)
                    .w(px(232.))
                    .flex_shrink_0()
                    .child(
                        shell::toolbar(cx).child(shell::title("需求")).child(
                            Button::new("first-work")
                                .small()
                                .primary()
                                .label("新建")
                                .disabled(self.busy() || loading_work)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.read_work(true, window, cx)
                                })),
                        ),
                    )
                    .child(div().p_3().text_color(cx.theme().muted_foreground).child(
                        if loading_work {
                            "正在核对本区需求…"
                        } else if self.error.is_some() {
                            "请核对底部提示"
                        } else {
                            "尚未启用本区文档"
                        },
                    )),
            )
            .child(
                shell::panel(cx)
                    .flex_1()
                    .child(
                        shell::toolbar(cx)
                            .child(shell::title(short_name(root)))
                            .child(
                                Button::new("policy")
                                    .small()
                                    .ghost()
                                    .disabled(self.busy())
                                    .label("配置预览")
                                    .tooltip("查看登记仓的挂载、同步、安装器与权限")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.load_policy(Source::Active, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("rescan")
                                    .small()
                                    .outline()
                                    .disabled(self.busy())
                                    .icon(shell::icon("refresh-cw"))
                                    .label("核对登记")
                                    .tooltip("重新扫描本区，核对仓、规则与占用   ⌘R")
                                    .on_click(
                                        cx.listener(|view, _, window, cx| view.refresh(window, cx)),
                                    ),
                            ),
                    )
                    .child(shell::empty(
                        "inbox",
                        "需求工作流",
                        "从左侧新建立项。首次使用前将核对本区文档根。",
                        cx,
                    )),
            );
        if self.docked(window) {
            let info = v_flex()
                .id("registered")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(shell::field(0, "客户目录", root.display().to_string(), cx))
                .child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("发现与策略配置"),
                        )
                        .child(
                            Button::new("empty-open-settings")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("settings").size(px(13.)))
                                .label("前往设置")
                                .on_click(cx.listener(|v, _, w, cx| v.open_settings(w, cx))),
                        ),
                );
            let paths: Vec<_> = profile
                .repositories
                .iter()
                .map(|item| item.relative_path.clone())
                .collect();
            let list = uniform_list("saved-checkouts", paths.len(), move |range, _, _| {
                range
                    .map(|i| {
                        let label = if paths[i] == Path::new(".") {
                            "根仓  ·  .".into()
                        } else {
                            paths[i].display().to_string()
                        };
                        h_flex()
                            .px_3()
                            .gap_2()
                            .h(px(32.))
                            .child(shell::icon("git-branch"))
                            .child(shell::text(("repo", i), label))
                    })
                    .collect()
            })
            .flex_1()
            .min_h_0();
            body = body.child(
                shell::panel(cx)
                    .w(px(294.))
                    .flex_shrink_0()
                    .child(
                        shell::toolbar(cx).child(shell::title(format!("已登记仓库   ·   {count}"))),
                    )
                    .child(list)
                    .child(info.flex_none().max_h(px(150.))),
            );
        }
        body.into_any_element()
    }

    /// 渲染底部状态栏左侧结构化上下文（按视图呈现指标、选中项、可清空标签筛选与可复制路径）。
    fn context_status_el(&self, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme();
        if self.selection.is_none()
            && self.policy.is_none()
            && self.active_view == PrimaryView::Git
            && let Some(p) = &self.git
        {
            let repo_short = self.repo_short_name(&p.snapshot.checkout.relative_path);
            let full_rel = self.repo_full_display(&p.snapshot.checkout.relative_path);
            let abs_copy = self
                .workspace_root_path()
                .map(|r| {
                    r.join(&p.snapshot.checkout.relative_path)
                        .display()
                        .to_string()
                })
                .unwrap_or_else(|| full_rel.clone());
            let branch = crate::repositories::head(&p.snapshot.head);
            let ahead_behind = p.snapshot.status.ahead_behind;
            let changes_len = p.snapshot.status.changes.len();
            let commits_len = p.snapshot.commits.len();
            let op = p.snapshot.status.operation.clone();
            let is_primary = p.snapshot.checkout.git_dir == p.snapshot.checkout.repo.common.path;
            let tip = p.status();
            let repo_tip = format!("{full_rel}\n{tip}\n点击复制检出路径");
            let branch_tip = branch.clone();
            let divider_color = t.border.opacity(0.6);
            return h_flex()
                .id("status-git-ctx")
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .gap_1p5()
                .items_center()
                .child(
                    h_flex()
                        .id("status-copy-checkout")
                        .flex_shrink_0()
                        .h(px(20.))
                        .px_1()
                        .gap_1()
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .tooltip(move |w, cx| Tooltip::new(repo_tip.clone()).build(w, cx))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.copy_with_receipt(abs_copy.clone(), "已复制检出路径".to_owned(), cx);
                        }))
                        .child(
                            shell::icon(if is_primary {
                                "folder-git-2"
                            } else {
                                "panels-top-left"
                            })
                            .size(px(12.))
                            .flex_shrink_0()
                            .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .max_w(px(180.))
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child(repo_short),
                        )
                        .child(shell::badge(
                            if is_primary { "主仓" } else { "工作树" },
                            if is_primary {
                                shell::Tone::Neutral
                            } else {
                                shell::Tone::Primary
                            },
                            cx,
                        )),
                )
                .child(div().w(px(1.)).h(px(10.)).flex_shrink_0().bg(divider_color))
                .child(
                    h_flex()
                        .id("status-git-branch")
                        .min_w_0()
                        .flex_shrink_1()
                        .overflow_hidden()
                        .gap_1()
                        .items_center()
                        .tooltip(move |w, cx| Tooltip::new(branch_tip.clone()).build(w, cx))
                        .child(
                            shell::icon("git-branch")
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .max_w(px(300.))
                                .truncate()
                                .text_color(t.foreground)
                                .child(branch),
                        )
                        .when_some(ahead_behind, |row, (a, b)| {
                            if a == 0 && b == 0 {
                                row
                            } else {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(t.link)
                                        .child(format!("↑{a} ↓{b}")),
                                )
                            }
                        }),
                )
                .child(div().w(px(1.)).h(px(10.)).flex_shrink_0().bg(divider_color))
                .when(changes_len > 0, |row| {
                    row.child(shell::badge(
                        format!("{changes_len} 变更"),
                        shell::Tone::Warning,
                        cx,
                    ))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(t.muted_foreground)
                        .child(format!("{commits_len} 提交")),
                )
                .when_some(op, |row, op_name| {
                    let op_tip =
                        format!("当前处于「{op_name}」中，点击前往工作区变更继续、跳过或中止");
                    row.child(
                        div()
                            .id("status-git-op")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .tooltip(move |w, cx| Tooltip::new(op_tip.clone()).build(w, cx))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.switch_git_mode(git::GitMode::Changes, w, cx);
                            }))
                            .child(shell::badge(
                                format!("{op_name}中"),
                                shell::Tone::Warning,
                                cx,
                            )),
                    )
                })
                .into_any_element();
        }

        if self.selection.is_none()
            && self.policy.is_none()
            && self.active_view == PrimaryView::Work
            && let Some(b) = &self.board
        {
            let counts = b.requirement_counts();
            let mut summary_parts = vec![format!("· {} 进行中", counts.in_progress)];
            if counts.review > 0 {
                summary_parts.push(format!("{} 验收中", counts.review));
            }
            if counts.attached_plan_drafts > 0 {
                summary_parts.push(format!("{} 待审草案", counts.attached_plan_drafts));
            }
            summary_parts.push(format!("{} 草稿", counts.standalone_drafts));
            let secondary = summary_parts.join(" · ");
            let tag_cnt = b.tag_filter_count();
            let selected = b.selected_summary();
            let root_full = b.vault_root_path().display().to_string();
            let root_copy = root_full.clone();
            let root_short = {
                let p = Path::new(&root_full);
                let mut comps = p
                    .components()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .rev()
                    .take(2)
                    .collect::<Vec<_>>();
                comps.reverse();
                if comps.is_empty() {
                    root_full.clone()
                } else {
                    comps.join("/")
                }
            };
            return h_flex()
                .id("status-work-ctx")
                .w_full()
                .flex_shrink_1()
                .min_w_0()
                .overflow_hidden()
                .gap_1p5()
                .items_center()
                .child(
                    shell::icon("list-checks")
                        .size(px(12.))
                        .flex_shrink_0()
                        .text_color(t.muted_foreground),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(t.foreground)
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{} 需求", counts.total_requirements)),
                )
                .child(div().flex_shrink_0().child(secondary))
                .when_some(selected, |row, (sid, st)| {
                    row.child(div().flex_shrink_0().child("·"))
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.foreground)
                                .child(sid),
                        )
                        .child(shell::badge(
                            st.clone(),
                            match st.as_str() {
                                "已完成" | "完成" => shell::Tone::Success,
                                "进行中" => shell::Tone::Primary,
                                "草稿" | "验收中" => shell::Tone::Warning,
                                "待核实" => shell::Tone::Danger,
                                _ => shell::Tone::Neutral,
                            },
                            cx,
                        ))
                })
                .when(tag_cnt > 0, |row| {
                    row.child(
                        shell::status_chip(
                            "status-clear-work-tags",
                            "tag",
                            format!("已选 {tag_cnt} 标签 ×"),
                            Some(shell::Tone::Primary),
                            cx,
                        )
                        .tooltip(|w, cx| Tooltip::new("点击清空标签筛选").build(w, cx))
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(b) = &mut v.board {
                                b.clear_tag_filters(cx);
                                cx.notify();
                            }
                        })),
                    )
                })
                .child(
                    h_flex()
                        .id("status-copy-vault")
                        .min_w_0()
                        .gap_1()
                        .px_1()
                        .h(px(20.))
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover).text_color(t.foreground))
                        .tooltip(move |w, cx| {
                            Tooltip::new(format!("点击复制文档库路径：\n{root_full}")).build(w, cx)
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.copy_with_receipt(
                                root_copy.clone(),
                                "已复制文档库路径".to_owned(),
                                cx,
                            );
                        }))
                        .child(
                            shell::icon("folder")
                                .size(px(11.))
                                .flex_shrink_0()
                                .text_color(t.muted_foreground),
                        )
                        .child(div().min_w_0().truncate().child(root_short)),
                )
                .into_any_element();
        }

        if self.selection.is_none()
            && self.policy.is_none()
            && self.active_view == PrimaryView::Documents
            && let Some(d) = &self.desk
        {
            let (vis, total, tag_cnt, sel) = d.status_metrics();
            return h_flex()
                .id("status-doc-ctx")
                .w_full()
                .flex_shrink_1()
                .min_w_0()
                .overflow_hidden()
                .gap_1p5()
                .items_center()
                .child(
                    shell::icon("book-open")
                        .size(px(12.))
                        .flex_shrink_0()
                        .text_color(t.muted_foreground),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(t.foreground)
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{vis} / {total} 篇")),
                )
                .when_some(sel, |row, (fname, fmt, lines)| {
                    row.child(div().flex_shrink_0().child("·"))
                        .child(shell::badge(fmt, shell::Tone::Neutral, cx))
                        .child(
                            div()
                                .max_w(px(200.))
                                .truncate()
                                .text_color(t.foreground)
                                .child(fname),
                        )
                        .child(div().flex_shrink_0().child(format!("{lines} 行")))
                })
                .when(tag_cnt > 0, |row| {
                    row.child(
                        shell::status_chip(
                            "status-clear-doc-tags",
                            "tag",
                            format!("已选 {tag_cnt} 标签 ×"),
                            Some(shell::Tone::Primary),
                            cx,
                        )
                        .tooltip(|w, cx| Tooltip::new("点击清空标签筛选").build(w, cx))
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(d) = &mut v.desk {
                                d.clear_tag_filters(cx);
                                cx.notify();
                            }
                        })),
                    )
                })
                .into_any_element();
        }

        let (icon_name, summary) = if let Some(selection) = &self.selection {
            ("folder-git-2", selection.status())
        } else if let Some(page) = &self.policy {
            ("settings", page.status())
        } else {
            match self.active_view {
                PrimaryView::Overview => (
                    "layout-grid",
                    self.session
                        .profile
                        .as_ref()
                        .map(|p| format!("空间总览 · 已登记 {} 仓", p.repositories.len()))
                        .unwrap_or_else(|| "空间总览".into()),
                ),
                PrimaryView::Mcp => (
                    "plug",
                    "仅本区 · 本机连接 · 配置含短期凭据，请勿转发".into(),
                ),
                PrimaryView::Settings => (
                    "settings",
                    "设置 · 外观、布局、发现、策略与文档库配置".into(),
                ),
                PrimaryView::Git => ("git-branch", "Git · 选择仓库或工作树".into()),
                PrimaryView::Ops => (
                    "terminal",
                    self.ops
                        .as_ref()
                        .map_or_else(|| "运维 · 正在核对".into(), ops::Ops::status),
                ),
                PrimaryView::Documents => (
                    "book-open",
                    self.desk
                        .as_ref()
                        .map_or_else(|| "文档 · 正在核对".into(), documents::Desk::status),
                ),
                PrimaryView::Work => (
                    "list-checks",
                    self.board
                        .as_ref()
                        .map(work::Board::status)
                        .or_else(|| {
                            self.session.profile.as_ref().map(|p| {
                                format!(
                                    "{}   ·   已登记 {} 仓   ·   Git 实况待核对",
                                    p.workspace.root.path.display(),
                                    p.repositories.len()
                                )
                            })
                        })
                        .unwrap_or_else(|| "工作区未选择   ·   ⌘O 选择目录".into()),
                ),
            }
        };
        let tip = summary.clone();
        h_flex()
            .id("status-ctx")
            .w_full()
            .flex_shrink_1()
            .min_w_0()
            .overflow_hidden()
            .gap_1p5()
            .items_center()
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .child(
                shell::icon(icon_name)
                    .size(px(12.))
                    .flex_shrink_0()
                    .text_color(t.muted_foreground),
            )
            .child(div().min_w_0().truncate().child(summary))
            .into_any_element()
    }
}

/// 超长客户名在顶栏标签截短，菜单和提示保留完整路径。
pub(super) fn short_name(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    if name.chars().count() > 24 {
        format!("{}…", name.chars().take(23).collect::<String>())
    } else {
        name.into_owned()
    }
}

impl Render for WorkspacePreview {
    /// 渲染单个工作区的主体（左导轨 + 当前激活一级视图 + 底部状态栏）。顶栏由 `AppShell` 统一渲染。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_feedback_notifications(window, cx);
        let owner = cx.weak_entity();
        if self.active_view == PrimaryView::Git
            && let Some(p) = &mut self.git
        {
            let show_sign =
                git::diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style)
                    .show_sign();
            let syntax_on = self.ui_state.git_syntax_highlight;
            let tab_width = self.ui_state.git_tab_width;
            p.reflow(show_sign, syntax_on, tab_width, window, cx);
        }
        if self.active_view == PrimaryView::Documents
            && let Some(desk) = &mut self.desk
        {
            let dark = cx.theme().is_dark();
            if desk.last_dark != Some(dark) {
                desk.last_dark = Some(dark);
                desk.warm_selected(dark);
            }
        }
        if self.active_view == PrimaryView::Documents
            && self
                .desk
                .as_ref()
                .is_some_and(documents::Desk::needs_selected_assets)
        {
            self.ensure_selected_assets(window, cx);
        }
        if self.active_view == PrimaryView::Work
            && self
                .board
                .as_ref()
                .is_some_and(work::Board::needs_work_images)
        {
            self.ensure_work_images(window, cx);
        }
        let body = if self.selection.is_some() {
            self.repositories(window, cx)
        } else if let Some(page) = &self.policy {
            self.policy_body(page, window, cx)
        } else {
            match self.active_view {
                PrimaryView::Overview => self.bento_overview_body(window, cx),
                PrimaryView::Mcp => self
                    .mcp
                    .as_ref()
                    .map(|panel| self.mcp_body(panel, window, cx))
                    .unwrap_or_else(|| {
                        shell::panel(cx)
                            .flex_1()
                            .child(
                                shell::toolbar(cx)
                                    .child(Spinner::new().xsmall())
                                    .child(shell::title("MCP · 正在读取本区授权与分工…")),
                            )
                            .child(shell::skeleton_list(6, cx))
                            .into_any_element()
                    }),
                PrimaryView::Ops => self
                    .ops
                    .as_ref()
                    .map(|ops| self.ops_body(ops, window, cx))
                    .unwrap_or_else(|| {
                        shell::panel(cx)
                            .flex_1()
                            .child(
                                shell::toolbar(cx)
                                    .child(Spinner::new().xsmall())
                                    .child(shell::title("运维 · 正在读取本区任务与服务…")),
                            )
                            .child(shell::skeleton_list(6, cx))
                            .into_any_element()
                    }),
                PrimaryView::Git => self
                    .git
                    .as_ref()
                    .map(|page| self.git_body(page, window, cx))
                    .unwrap_or_else(|| {
                        shell::panel(cx)
                            .flex_1()
                            .child(
                                shell::toolbar(cx).child(shell::title("Git")).child(
                                    Button::new("git-open-picker")
                                        .small()
                                        .primary()
                                        .icon(shell::icon("folder-git-2"))
                                        .label("选择仓库或工作树")
                                        .on_click(
                                            cx.listener(|v, _, w, cx| v.pick_checkout(w, cx)),
                                        ),
                                ),
                            )
                            .child(shell::empty(
                                "git-branch",
                                "单仓 Git",
                                "选择已登记主仓或受管工作树开始浏览。",
                                cx,
                            ))
                            .into_any_element()
                    }),
                PrimaryView::Documents => self
                    .desk
                    .as_ref()
                    .map(|desk| self.document_body(desk, window, cx))
                    .unwrap_or_else(|| {
                        shell::panel(cx)
                            .flex_1()
                            .child(
                                shell::toolbar(cx)
                                    .child(Spinner::new().xsmall())
                                    .child(shell::title("文档 · 正在核对本区文档根…")),
                            )
                            .child(shell::skeleton_list(6, cx))
                            .into_any_element()
                    }),
                PrimaryView::Settings => self
                    .settings
                    .as_ref()
                    .map(|page| self.settings_body(page, window, cx))
                    .unwrap_or_else(|| {
                        shell::panel(cx)
                            .flex_1()
                            .child(
                                shell::toolbar(cx)
                                    .child(Spinner::new().xsmall())
                                    .child(shell::title("设置 · 正在读取配置…")),
                            )
                            .child(shell::skeleton_list(6, cx))
                            .into_any_element()
                    }),
                PrimaryView::Work => self.home(window, cx),
            }
        };
        let rail_index = if self.selection.is_some() || self.policy.is_some() {
            PrimaryView::Work.index()
        } else {
            self.active_view.index()
        };
        let center_items: Vec<AnyElement> = Vec::new();

        let mut right_actions: Vec<AnyElement> = vec![
            shell::status_action("status-act-cmd", "⌘K", "命令中心", cx)
                .on_click(|_, w, cx| w.dispatch_action(Box::new(OpenCommandCenter), cx))
                .into_any_element(),
        ];
        if self.active_view == PrimaryView::Git {
            right_actions.push(
                shell::status_action("status-act-refs", "⌘B", "引用栏", cx)
                    .on_click(cx.listener(|v, _, w, cx| v.toggle_sidebar(w, cx)))
                    .into_any_element(),
            );
            right_actions.push(
                shell::status_action("status-act-files", "⌘P", "文件", cx)
                    .on_click(cx.listener(|v, _, w, cx| v.trigger_git_palette(true, w, cx)))
                    .into_any_element(),
            );
        } else {
            right_actions.push(
                shell::status_action("status-act-overview", "⌘0", "总览", cx)
                    .on_click(cx.listener(|v, _, w, cx| v.toggle_overview(w, cx)))
                    .into_any_element(),
            );
            right_actions.push(
                shell::status_action("status-act-refresh", "⌘R", "刷新", cx)
                    .on_click(cx.listener(|v, _, w, cx| v.refresh(w, cx)))
                    .into_any_element(),
            );
        }
        let mut right_extras: Vec<AnyElement> = Vec::new();
        if self.active_view == PrimaryView::Git
            && let Some(p) = &self.git
        {
            let term_open = p.term.open;
            let t = cx.theme();
            let toggle = h_flex()
                .id("status-term-toggle")
                .flex_shrink_0()
                .h(px(20.))
                .px_2()
                .gap_1()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(crate::themes::type_scale(cx).caption)
                .when(term_open, |el| {
                    el.bg(t.primary.opacity(0.12))
                        .text_color(t.primary)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!term_open, |el| {
                    el.text_color(t.muted_foreground)
                        .hover(|s| s.bg(t.list_hover).text_color(t.foreground))
                })
                .tooltip(|w, cx| Tooltip::new("显示或收起底部单仓终端抽屉").build(w, cx))
                .on_click(cx.listener(|v, _, w, cx| {
                    let open_now = if let Some(p) = &mut v.git {
                        p.term.open = !p.term.open;
                        if !p.term.open {
                            p.term.expanded = false;
                        }
                        p.term.open
                    } else {
                        false
                    };
                    if open_now
                        && let Some(p) = &v.git
                        && p.term.active_bg_run.is_none()
                        && v.latest_bg_for_checkout(&p.snapshot.checkout).is_none()
                    {
                        v.ensure_active_terminal_shell(w, cx);
                    }
                    cx.notify();
                }))
                .child(shell::icon("terminal").size(px(12.)))
                .child("终端");
            right_extras.push(toggle.into_any_element());
        }
        if let Some(pill) = self.render_bg_status_pill(cx) {
            right_extras.push(pill);
        }
        let left_context = self.context_status_el(cx);
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|view, ev: &MouseMoveEvent, _, cx| {
                // 1. DAG 画布节点拖拽移动
                if let Some(drag) = view.ops.as_ref().and_then(|o| o.cicd.dragging_node.clone()) {
                    if let Some(o) = &mut view.ops {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            let moved = drag.moved;
                            o.cicd.dragging_node = None;
                            if moved {
                                view.persist_cicd_config_v2("已更新节点画布位置", cx);
                            } else {
                                cx.notify();
                            }
                            return;
                        }
                        let zoom = o.cicd.studio_zoom.clamp(0.65, 1.5);
                        let dx = (ev.position.x.as_f32() - drag.start_mouse.0) / zoom;
                        let dy = (ev.position.y.as_f32() - drag.start_mouse.1) / zoom;
                        let moved = dx.abs() > 2.0 || dy.abs() > 2.0 || drag.moved;
                        if let Some(d) = &mut o.cicd.dragging_node {
                            d.moved = moved;
                        }
                        if let Some(pipe) = o.cicd.active_pipeline_mut()
                            && let Some(job) = pipe.jobs.iter_mut().find(|j| j.id == drag.job_id)
                        {
                            job.ui_pos = Some(gitspace_domain::cicd::CanvasPos {
                                x: (drag.start_pos.0 + dx).max(12.0),
                                y: (drag.start_pos.1 + dy).max(12.0),
                            });
                        }
                        cx.notify();
                    }
                    return;
                }
                // 2. DAG 画布空白区平移
                if let Some((start_mouse, start_pan)) =
                    view.ops.as_ref().and_then(|o| o.cicd.panning_canvas)
                {
                    if let Some(o) = &mut view.ops {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            o.cicd.panning_canvas = None;
                            cx.notify();
                            return;
                        }
                        o.cicd.studio_pan = (
                            start_pan.0 + (ev.position.x.as_f32() - start_mouse.0),
                            start_pan.1 + (ev.position.y.as_f32() - start_mouse.1),
                        );
                        cx.notify();
                    }
                    return;
                }
                // 3. DAG 输出端口拉线建立依赖（实时命中检测与防环判断）
                if let Some(wire) = view.ops.as_ref().and_then(|o| o.cicd.wiring_edge.clone()) {
                    if let Some(o) = &mut view.ops {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            o.cicd.wiring_edge = None;
                            cx.notify();
                            return;
                        }
                        let origin = o.cicd.canvas_origin.get();
                        let zoom = o.cicd.studio_zoom.clamp(0.65, 1.5);
                        let pan = o.cicd.studio_pan;
                        let cx_pos = (ev.position.x.as_f32() - origin.0 - pan.0) / zoom;
                        let cy_pos = (ev.position.y.as_f32() - origin.1 - pan.1) / zoom;
                        let (hit, would_cycle) = o
                            .cicd
                            .active_pipeline()
                            .map(|pipe| {
                                let mut found: Option<String> = None;
                                for (jidx, j) in pipe.jobs.iter().enumerate() {
                                    if j.id == wire.from_job_id {
                                        continue;
                                    }
                                    let p = j.ui_pos.unwrap_or(gitspace_domain::cicd::CanvasPos {
                                        x: 48.0 + (jidx % 3) as f32 * 316.0,
                                        y: 64.0 + (jidx / 3) as f32 * 128.0,
                                    });
                                    if cx_pos >= p.x - 16.0
                                        && cx_pos <= p.x + 248.0
                                        && cy_pos >= p.y - 8.0
                                        && cy_pos <= p.y + 106.0
                                    {
                                        found = Some(j.id.clone());
                                        break;
                                    }
                                }
                                let cyc = found.as_deref().is_some_and(|tid| {
                                    gitspace_domain::cicd::would_create_cycle_with_stages(
                                        &pipe.stages,
                                        &pipe.jobs,
                                        &wire.from_job_id,
                                        tid,
                                    )
                                });
                                (found, cyc)
                            })
                            .unwrap_or((None, false));
                        if let Some(w) = &mut o.cicd.wiring_edge {
                            w.cursor_canvas = (cx_pos, cy_pos);
                            w.hover_target_id = hit;
                            w.would_cycle = would_cycle;
                        }
                        cx.notify();
                    }
                    return;
                }
                if let Some((start_y, start_h)) =
                    view.ops.as_ref().and_then(|o| o.cicd.dragging_log_split)
                {
                    if let Some(o) = &mut view.ops {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            o.cicd.dragging_log_split = None;
                            cx.notify();
                            return;
                        }
                        let next_h =
                            (start_h + (ev.position.y.as_f32() - start_y)).clamp(110.0, 560.0);
                        o.cicd.summary_height = Some(next_h);
                        cx.notify();
                    }
                    return;
                }
                let Some((col, start_x, start_w)) = view.dragging_commit_col else {
                    return;
                };
                if ev.pressed_button != Some(MouseButton::Left) {
                    view.dragging_commit_col = None;
                    view.persist_ui_state(cx);
                    cx.notify();
                    return;
                }
                let delta = (ev.position.x.as_f32() - start_x).round() as i32;
                let next_w = (start_w as i32 - delta).clamp(52, 260) as u16;
                match col {
                    0 => view.ui_state.git_col_author_w = next_w.clamp(64, 240),
                    1 => view.ui_state.git_col_date_w = next_w.clamp(60, 160),
                    _ => view.ui_state.git_col_sha_w = next_w.clamp(52, 140),
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    let mut changed = false;
                    let mut persist_msg: Option<&'static str> = None;
                    if let Some(o) = &mut view.ops {
                        if let Some(drag) = o.cicd.dragging_node.take() {
                            changed = true;
                            if drag.moved {
                                persist_msg = Some("已保存 DAG 节点位置");
                            }
                        }
                        if o.cicd.panning_canvas.take().is_some() {
                            changed = true;
                        }
                        if let Some(wire) = o.cicd.wiring_edge.take() {
                            changed = true;
                            if let Some(tid) = wire.hover_target_id
                                && !wire.would_cycle
                                && let Some(pipe) = o.cicd.active_pipeline_mut()
                                && let Some(tgt) = pipe.jobs.iter_mut().find(|j| j.id == tid)
                                && !tgt.needs.iter().any(|d| d.job_id == wire.from_job_id)
                            {
                                tgt.needs.push(gitspace_domain::cicd::JobDependency {
                                    job_id: wire.from_job_id,
                                    trigger: gitspace_domain::cicd::DependencyTrigger::OnSuccess,
                                });
                                persist_msg = Some("已建立 DAG 依赖连线");
                            }
                        }
                        if o.cicd.dragging_log_split.take().is_some() {
                            changed = true;
                        }
                    }
                    if view.dragging_commit_col.take().is_some() {
                        view.persist_ui_state(cx);
                        changed = true;
                    }
                    if let Some(msg) = persist_msg {
                        view.persist_cicd_config_v2(msg, cx);
                    } else if changed {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    let mut changed = false;
                    let mut persist_msg: Option<&'static str> = None;
                    if let Some(o) = &mut view.ops {
                        if let Some(drag) = o.cicd.dragging_node.take() {
                            changed = true;
                            if drag.moved {
                                persist_msg = Some("已保存 DAG 节点位置");
                            }
                        }
                        if o.cicd.panning_canvas.take().is_some() {
                            changed = true;
                        }
                        if o.cicd.wiring_edge.take().is_some() {
                            changed = true;
                        }
                        if o.cicd.dragging_log_split.take().is_some() {
                            changed = true;
                        }
                    }
                    if view.dragging_commit_col.take().is_some() {
                        view.persist_ui_state(cx);
                        changed = true;
                    }
                    if let Some(msg) = persist_msg {
                        view.persist_cicd_config_v2(msg, cx);
                    } else if changed {
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !window.has_active_dialog(cx)
                    && view.active_view == PrimaryView::Ops
                    && let Some(o) = &mut view.ops
                    && o.mode == ops::Mode::Pipelines
                    && o.cicd.view_mode == ops::cicd::CicdViewMode::Studio
                {
                    if event.keystroke.key == "escape"
                        && (o.cicd.wiring_edge.take().is_some()
                            || o.cicd.selected_edge.take().is_some())
                    {
                        cx.notify();
                        return;
                    }
                    if matches!(event.keystroke.key.as_str(), "backspace" | "delete")
                        && o.cicd.selected_job_id.is_none()
                        && let Some((from_id, to_id)) = o.cicd.selected_edge.take()
                    {
                        if let Some(pipe) = o.cicd.active_pipeline_mut()
                            && let Some(tgt) = pipe.jobs.iter_mut().find(|j| j.id == to_id)
                        {
                            tgt.needs.retain(|d| d.job_id != from_id);
                        }
                        view.persist_cicd_config_v2("已删除 DAG 依赖连线", cx);
                        return;
                    }
                }
                if event.keystroke.key == "escape" && !window.has_active_dialog(cx) {
                    if view.active_view == PrimaryView::Git
                        && (view.close_diff_find(window, cx)
                            || view.clear_diff_selection(cx)
                            || view.clear_repo_file_selection(cx))
                    {
                        cx.stop_propagation();
                        return;
                    }
                    view.cancel(window, cx);
                } else if view.pane_navigation_focused(window)
                    && view.selection.is_none()
                    && view.policy.is_none()
                {
                    match view.active_view {
                        PrimaryView::Git if view.git.is_some() => {
                            view.navigate_git(event, window, cx);
                        }
                        PrimaryView::Documents if view.desk.is_some() => {
                            view.navigate_documents(&event.keystroke.key, window, cx);
                        }
                        PrimaryView::Work if view.board.is_some() => {
                            view.navigate_work(event, window, cx);
                        }
                        _ => {}
                    }
                } else if view.focus.is_focused(window) && view.policy.is_some() {
                    view.navigate_policy(&event.keystroke.key, window, cx);
                } else if view.focus.is_focused(window) {
                    view.navigate(&event.keystroke.key, window, cx);
                }
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .pt_1()
                    .pr_2()
                    .pb_1()
                    .child(shell::rail(
                        rail_index,
                        self.may_switch_view(),
                        self.pending_approvals_count(),
                        move |index, window, cx| {
                            let _ =
                                owner.update(cx, |view, cx| view.navigate_view(index, window, cx));
                        },
                        window,
                        cx,
                    ))
                    .child(h_flex().flex_1().min_w_0().min_h_0().h_full().child(body)),
            )
            .child(shell::status_bar(
                left_context,
                center_items,
                right_extras,
                right_actions,
                cx,
            ))
    }
}

#[cfg(test)]
mod watch_state_tests {
    use super::WorkspaceWatchState;

    #[test]
    fn local_work_dirty_does_not_swallow_external_signal_seq() {
        let mut st = WorkspaceWatchState::new(10);
        assert!(!st.pending_work());
        st.mark_local_work_dirty();
        assert!(st.pending_work());
        assert_eq!(st.received("work"), 10);
        st.mark_local_work_applied_up_to(1);
        assert!(!st.pending_work());
        // 随后到达的外部信号 seq=11 仍高于 received("work")=10，不会被本地代次吞掉。
        st.bump_received("work", 11);
        assert!(st.pending_work());
        assert_eq!(st.received("work"), 11);
        st.mark_applied_up_to("work", 11);
        assert!(!st.pending_work());
    }
}
