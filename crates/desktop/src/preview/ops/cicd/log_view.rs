//! CI/CD 独立执行日志面板实体（`Entity<CicdLogView>`）。
//! 高频构建/上传/CD 日志流仅更新并重绘本实体，不触发 `WorkspacePreview` 全树重绘。

use super::*;

/// 日志面板向宿主 `WorkspacePreview` 上报的布局/标签协作事件。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::preview::ops) enum CicdLogEvent {
    /// 请求增减上方摘要/战情区高度（正值增高摘要区，负值增高日志区）。
    AdjustSummaryHeight(f32),
    /// 用户切换了日志区最大化状态，宿主需同步显隐上方摘要面板与分割条。
    ToggleMaximize,
    /// 当前激活的仓库日志标签发生变化，宿主战情行高亮需同步刷新。
    ActiveTabChanged,
}

/// 单行 CI/CD 日志的预分类严重级别（避免每帧重复执行 `to_ascii_lowercase`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::preview::ops) enum LogSeverity {
    /// 普通输出。
    Normal,
    /// 错误、断言失败或拦截输出。
    Error,
    /// 警告输出。
    Warning,
    /// 子阶段分隔标题。
    Stage,
    /// 校验或步骤成功输出。
    Success,
}

/// 按关键字对单行 CI/CD 日志进行严重级别分类。
pub(in crate::preview::ops) fn classify_log_severity(line: &str) -> LogSeverity {
    let lower = line.to_ascii_lowercase();
    if ["[warn", "warning:", "清理告警"]
        .iter()
        .any(|k| lower.contains(k))
    {
        LogSeverity::Warning
    } else if [
        "[error",
        "error:",
        "[fail]",
        "[步骤失败]",
        "[预检拦截]",
        "permission denied",
        "fatal:",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        LogSeverity::Error
    } else if lower.contains("[子阶段]") {
        LogSeverity::Stage
    } else if ["[pass]", "[success]"].iter().any(|k| lower.contains(k)) {
        LogSeverity::Success
    } else {
        LogSeverity::Normal
    }
}

/// 完整重建单组日志行的严重级别缓存（用于任意替换、重载或清空场景，杜绝陈旧缓存）。
fn rebuild_severities(lines: &[String], cache: &mut Vec<LogSeverity>) {
    cache.clear();
    cache.reserve(lines.len());
    cache.extend(lines.iter().map(|s| classify_log_severity(s)));
}

/// 以滑窗方式向日志缓冲区与严重级别缓存同步追加新行（上限 `max_lines`，杜绝偏移错位）。
fn push_capped_with_severities(
    lines: &mut Vec<String>,
    severities: &mut Vec<LogSeverity>,
    batch: Vec<String>,
    max_lines: usize,
) {
    if severities.len() != lines.len() {
        rebuild_severities(lines, severities);
    }
    for line in batch {
        if lines.len() >= max_lines {
            let drop_n = lines.len() - max_lines.saturating_sub(1);
            lines.drain(..drop_n);
            severities.drain(..drop_n);
        }
        severities.push(classify_log_severity(&line));
        lines.push(line);
    }
}

/// 独立持有的 CI/CD 日志状态与滚动视图。
pub(in crate::preview::ops) struct CicdLogView {
    live_logs: Vec<String>,
    live_severities: Vec<LogSeverity>,
    tab_log_lines: Vec<String>,
    tab_severities: Vec<LogSeverity>,
    log_tab: LogViewTab,
    open_log_repos: Vec<String>,
    closed_log_repos: BTreeSet<String>,
    repo_log_stages: BTreeMap<String, Option<RepoLogStage>>,
    uniform_scroll: UniformListScrollHandle,
    log_follow: bool,
    /// 全部、错误、告警、阶段和首尾错误上下文。
    severity_view: usize,
    log_just_jumped: bool,
    log_maximized: bool,
    running: bool,
    active_run_header: Option<String>,
    targets: Vec<TargetRunRecord>,
    /// v2 战情台选中的节点/步骤日志文件覆写（`(标题, 路径)`）。
    override_file: Option<(String, String)>,
    override_lines: Vec<String>,
    override_severities: Vec<LogSeverity>,
    override_seq: u64,
    override_refresh_inflight: bool,
    override_last_len: Option<(String, u64)>,
}

impl EventEmitter<CicdLogEvent> for CicdLogView {}

impl CicdLogView {
    /// 创建初始日志面板实体并按历史目标同步打开的仓库日志标签。
    pub(super) fn new(
        initial_logs: Vec<String>,
        initial_targets: Vec<TargetRunRecord>,
        active_run_header: Option<String>,
    ) -> Self {
        let live_severities = initial_logs
            .iter()
            .map(|s| classify_log_severity(s))
            .collect();
        let mut this = Self {
            live_logs: initial_logs,
            live_severities,
            tab_log_lines: Vec::new(),
            tab_severities: Vec::new(),
            log_tab: LogViewTab::Summary,
            open_log_repos: Vec::new(),
            closed_log_repos: BTreeSet::new(),
            repo_log_stages: BTreeMap::new(),
            uniform_scroll: UniformListScrollHandle::new(),
            log_follow: true,
            log_just_jumped: false,
            severity_view: 0,
            log_maximized: false,
            running: false,
            active_run_header,
            targets: initial_targets,
            override_file: None,
            override_lines: Vec::new(),
            override_severities: Vec::new(),
            override_seq: 0,
            override_refresh_inflight: false,
            override_last_len: None,
        };
        this.sync_open_log_repos_inner();
        this
    }

    /// 返回当前日志区是否最大化。
    pub(super) fn is_maximized(&self) -> bool {
        self.log_maximized
    }

    /// 导出最近总日志尾部（供外部安装/脚本失败提示提取最后一行错误）。
    pub(in crate::preview::ops) fn live_logs(&self) -> &[String] {
        &self.live_logs
    }

    /// 格式化当前运行标题栏文本。
    pub(super) fn format_run_header(rec: &CicdRunRecord) -> String {
        format!(
            "{} · {} · {}",
            rec.started_at,
            rec.env_name,
            if rec.passed {
                "通过"
            } else if rec.cancelled {
                "已中止"
            } else {
                "存在失败"
            }
        )
    }

    /// 滚动当前虚拟化日志列表至末尾可见行。
    fn scroll_active_to_bottom(&self) {
        let len = if self.override_file.is_some() {
            self.override_lines.len()
        } else if self.log_tab == LogViewTab::Summary {
            self.live_logs.len()
        } else {
            self.tab_log_lines.len()
        };
        if len > 0 {
            self.uniform_scroll
                .scroll_to_item(len - 1, ScrollStrategy::Bottom);
        }
    }

    /// 切换回「总日志」标签并跳到底部跟随。
    pub(super) fn focus_summary(&mut self, cx: &mut Context<Self>) {
        self.override_seq = self.override_seq.wrapping_add(1);
        self.override_refresh_inflight = false;
        self.override_last_len = None;
        self.override_file = None;
        self.override_lines.clear();
        self.override_severities.clear();
        self.log_tab = LogViewTab::Summary;
        self.tab_log_lines.clear();
        self.tab_severities.clear();
        self.log_follow = true;
        self.log_just_jumped = true;
        self.scroll_active_to_bottom();
        cx.emit(CicdLogEvent::ActiveTabChanged);
        cx.notify();
    }

    /// 聚焦展示 v2 战情台选中的指定节点/步骤日志文件（后台线程读取，防阻塞 UI）。
    pub(super) fn focus_file_log(&mut self, label: String, path: String, cx: &mut Context<Self>) {
        self.override_seq = self.override_seq.wrapping_add(1);
        let seq = self.override_seq;
        self.override_refresh_inflight = false;
        self.override_last_len = None;
        self.override_lines = vec!["正在读取日志…".into()];
        rebuild_severities(&self.override_lines, &mut self.override_severities);
        self.override_file = Some((label, path.clone()));
        self.log_follow = true;
        self.log_just_jumped = true;
        self.scroll_active_to_bottom();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    let lines = read_log_tail_lines(Path::new(&path), 1500)
                        .unwrap_or_else(|e| vec![format!("读取日志失败 · {e}")]);
                    (path, len, lines)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.override_seq != seq {
                    return;
                }
                v.override_lines = loaded.2;
                rebuild_severities(&v.override_lines, &mut v.override_severities);
                v.override_last_len = Some((loaded.0, loaded.1));
                if v.log_follow {
                    v.scroll_active_to_bottom();
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 刷新当前 v2 覆写日志文件内容（后台线程异步检测长度与读尾行，防阻塞 120ms 轮询）。
    pub(super) fn refresh_override_file_log(
        &mut self,
        last_override_len: &mut Option<(String, u64)>,
        cx: &mut Context<Self>,
    ) {
        let Some((_, ref path)) = self.override_file else {
            self.override_last_len = None;
            self.override_refresh_inflight = false;
            *last_override_len = None;
            return;
        };
        if let Some(ref saved) = self.override_last_len
            && saved.0 == *path
        {
            *last_override_len = Some(saved.clone());
        }
        if self.override_refresh_inflight {
            return;
        }
        let path_owned = path.clone();
        let prev_len = self
            .override_last_len
            .as_ref()
            .and_then(|(p, l)| (p == path).then_some(*l))
            .or_else(|| {
                last_override_len
                    .as_ref()
                    .and_then(|(p, l)| (p == path).then_some(*l))
            });
        let seq = self.override_seq;
        self.override_refresh_inflight = true;
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let len = std::fs::metadata(&path_owned).map(|m| m.len()).unwrap_or(0);
                    if prev_len == Some(len) {
                        return (path_owned, len, None);
                    }
                    let lines = read_log_tail_lines(Path::new(&path_owned), 1500).ok();
                    (path_owned, len, lines)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.override_seq != seq {
                    return;
                }
                v.override_refresh_inflight = false;
                v.override_last_len = Some((outcome.0, outcome.1));
                if let Some(lines) = outcome.2 {
                    v.override_lines = lines;
                    rebuild_severities(&v.override_lines, &mut v.override_severities);
                    if v.log_follow {
                        v.scroll_active_to_bottom();
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 清空全部仓库日志标签状态并回到「总日志」。
    pub(super) fn reset_log_tabs_inner(&mut self) {
        self.override_seq = self.override_seq.wrapping_add(1);
        self.override_refresh_inflight = false;
        self.override_last_len = None;
        self.override_file = None;
        self.override_lines.clear();
        self.override_severities.clear();
        self.log_tab = LogViewTab::Summary;
        self.tab_log_lines.clear();
        self.tab_severities.clear();
        self.open_log_repos.clear();
        self.closed_log_repos.clear();
        self.repo_log_stages.clear();
    }

    /// 清空历史并准备开始新一轮流水线、脚本或 mise 任务输出。
    pub(in crate::preview::ops) fn reset_for_new_run(
        &mut self,
        initial_targets: Vec<TargetRunRecord>,
        header_line: Option<String>,
        running: bool,
        cx: &mut Context<Self>,
    ) {
        self.running = running;
        self.active_run_header = None;
        self.targets = initial_targets;
        self.live_logs.clear();
        self.live_severities.clear();
        if let Some(line) = header_line {
            self.live_severities.push(classify_log_severity(&line));
            self.live_logs.push(line);
        }
        self.reset_log_tabs_inner();
        self.log_follow = true;
        self.log_just_jumped = true;
        self.scroll_active_to_bottom();
        cx.notify();
    }

    /// 清除面板状态与全部日志内容（点击「清除状态」时调用）。
    pub(super) fn clear_state(&mut self, cx: &mut Context<Self>) {
        self.running = false;
        self.active_run_header = None;
        self.targets.clear();
        self.live_logs.clear();
        self.live_severities.clear();
        self.reset_log_tabs_inner();
        self.log_maximized = false;
        cx.notify();
    }

    /// 追加一批总日志行（自动维持 1000 行上限与严重级别缓存严格同步，并仅重绘日志实体）。
    pub(in crate::preview::ops) fn append_summary_logs(
        &mut self,
        lines: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if lines.is_empty() {
            return;
        }
        if self.log_follow && self.log_just_jumped {
            self.log_just_jumped = false;
        }
        push_capped_with_severities(&mut self.live_logs, &mut self.live_severities, lines, 1000);
        if self.log_tab == LogViewTab::Summary && self.log_follow {
            self.scroll_active_to_bottom();
        }
        cx.notify();
    }

    /// 在运行结束后一次性同步最终目标、日志尾部，并按需自动聚焦失败阶段日志标签。
    pub(super) fn finish_run(
        &mut self,
        targets: Vec<TargetRunRecord>,
        log_tail: Vec<String>,
        active_run_header: Option<String>,
        auto_open_failed: Option<(String, RepoLogStage)>,
        cx: &mut Context<Self>,
    ) {
        self.running = false;
        self.targets = targets;
        self.live_logs = log_tail;
        rebuild_severities(&self.live_logs, &mut self.live_severities);
        self.active_run_header = active_run_header;
        self.sync_open_log_repos_inner();
        if let Some((tid, stage)) = auto_open_failed {
            self.open_repo_log_tab_inner(&tid, Some(stage));
            cx.emit(CicdLogEvent::ActiveTabChanged);
        } else if self.log_follow {
            self.scroll_active_to_bottom();
        }
        cx.notify();
    }

    /// 在加载历史记录回看时替换日志内容与目标标签，并按需聚焦失败目标。
    pub(super) fn load_history_run(
        &mut self,
        targets: Vec<TargetRunRecord>,
        log_tail: Vec<String>,
        active_run_header: Option<String>,
        auto_open_failed: Option<(String, RepoLogStage)>,
        cx: &mut Context<Self>,
    ) {
        self.running = false;
        self.targets = targets;
        self.live_logs = log_tail;
        rebuild_severities(&self.live_logs, &mut self.live_severities);
        self.active_run_header = active_run_header;
        self.reset_log_tabs_inner();
        self.sync_open_log_repos_inner();
        if let Some((tid, stage)) = auto_open_failed {
            self.open_repo_log_tab_inner(&tid, Some(stage));
        } else {
            self.log_follow = true;
            self.log_just_jumped = true;
            self.scroll_active_to_bottom();
        }
        cx.emit(CicdLogEvent::ActiveTabChanged);
        cx.notify();
    }

    /// 结束非流水线运行（外部 Bash 脚本 / mise / 远端运维）时更新运行态标志。
    pub(in crate::preview::ops) fn set_running(&mut self, running: bool, cx: &mut Context<Self>) {
        self.running = running;
        cx.notify();
    }

    /// 同步打开的仓库日志标签（自动纳入新生成日志的目标，尊重用户手动关闭集合）。
    fn sync_open_log_repos_inner(&mut self) {
        let valid_ids: BTreeSet<&str> = self
            .targets
            .iter()
            .filter(|r| target_has_any_log(r))
            .map(|r| r.id.as_str())
            .collect();
        self.open_log_repos
            .retain(|id| valid_ids.contains(id.as_str()));
        self.closed_log_repos
            .retain(|id| valid_ids.contains(id.as_str()));
        for rec in &self.targets {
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
            self.tab_severities.clear();
        }
    }

    /// 计算当前激活仓库日志标签实际生效的 `(target_id, 阶段, 日志文件路径)`。
    fn resolved_active_log_source(&self) -> Option<(String, RepoLogStage, String)> {
        let LogViewTab::Repo(ref id) = self.log_tab else {
            return None;
        };
        let rec = self.targets.iter().find(|r| &r.id == id)?;
        let pinned = self.repo_log_stages.get(id).copied().flatten();
        resolve_repo_log_stage(rec, pinned).map(|(stage, path)| (id.clone(), stage, path))
    }

    /// 重新加载指定仓库标签对应阶段的日志内容并跳到底部跟随。
    fn reload_repo_log_lines(&mut self, target_id: &str) {
        if let Some(rec) = self.targets.iter().find(|r| r.id == target_id) {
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
        rebuild_severities(&self.tab_log_lines, &mut self.tab_severities);
        self.log_follow = true;
        self.log_just_jumped = true;
        self.scroll_active_to_bottom();
    }

    fn open_repo_log_tab_inner(&mut self, target_id: &str, stage_override: Option<RepoLogStage>) {
        self.override_file = None;
        self.override_lines.clear();
        self.override_severities.clear();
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

    /// 打开并聚焦指定仓库日志标签；`stage_override` 为 `Some` 时锁定该阶段。
    pub(super) fn open_repo_log_tab(
        &mut self,
        target_id: &str,
        stage_override: Option<RepoLogStage>,
        cx: &mut Context<Self>,
    ) {
        self.open_repo_log_tab_inner(target_id, stage_override);
        cx.emit(CicdLogEvent::ActiveTabChanged);
        cx.notify();
    }

    /// 设置指定仓库的阶段显示模式（`None` = 自动跟随最新阶段），并刷新当前视图。
    fn set_repo_log_stage(
        &mut self,
        target_id: &str,
        pinned: Option<RepoLogStage>,
        cx: &mut Context<Self>,
    ) {
        self.override_file = None;
        self.override_lines.clear();
        self.override_severities.clear();
        self.closed_log_repos.remove(target_id);
        if !self.open_log_repos.iter().any(|x| x == target_id) {
            self.open_log_repos.push(target_id.to_owned());
        }
        self.repo_log_stages.insert(target_id.to_owned(), pinned);
        self.log_tab = LogViewTab::Repo(target_id.to_owned());
        self.reload_repo_log_lines(target_id);
        cx.emit(CicdLogEvent::ActiveTabChanged);
        cx.notify();
    }

    /// 关闭指定仓库日志标签；若关闭的是当前激活标签则平滑切换到相邻标签或「总日志」。
    fn close_repo_log_tab(&mut self, target_id: &str, cx: &mut Context<Self>) {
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
                self.tab_severities.clear();
                self.log_follow = true;
                self.log_just_jumped = true;
                self.scroll_active_to_bottom();
            }
            cx.emit(CicdLogEvent::ActiveTabChanged);
        }
        cx.notify();
    }

    /// 重新打开所有已有日志文件的仓库标签。
    fn reopen_all_log_repos(&mut self, cx: &mut Context<Self>) {
        self.closed_log_repos.clear();
        self.sync_open_log_repos_inner();
        cx.notify();
    }

    /// 关闭全部仓库日志标签并回到「总日志」。
    fn close_all_log_repos(&mut self, cx: &mut Context<Self>) {
        for id in self.open_log_repos.drain(..) {
            self.closed_log_repos.insert(id);
        }
        self.log_tab = LogViewTab::Summary;
        self.tab_log_lines.clear();
        self.tab_severities.clear();
        self.log_follow = true;
        self.log_just_jumped = true;
        self.scroll_active_to_bottom();
        cx.emit(CicdLogEvent::ActiveTabChanged);
        cx.notify();
    }
}

impl Render for CicdLogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (shown_logs, severities) = if self.override_file.is_some() {
            if self.override_severities.len() != self.override_lines.len() {
                rebuild_severities(&self.override_lines, &mut self.override_severities);
            }
            (
                self.override_lines.as_slice(),
                self.override_severities.as_slice(),
            )
        } else if self.log_tab == LogViewTab::Summary {
            if self.live_severities.len() != self.live_logs.len() {
                rebuild_severities(&self.live_logs, &mut self.live_severities);
            }
            (self.live_logs.as_slice(), self.live_severities.as_slice())
        } else {
            if self.tab_severities.len() != self.tab_log_lines.len() {
                rebuild_severities(&self.tab_log_lines, &mut self.tab_severities);
            }
            (
                self.tab_log_lines.as_slice(),
                self.tab_severities.as_slice(),
            )
        };
        let tagged: Vec<(&str, LogSeverity)> = shown_logs
            .iter()
            .zip(severities.iter())
            .map(|(s, sv)| (s.as_str(), *sv))
            .collect();
        let focus = match self.severity_view {
            4 => tagged.iter().position(|(_, sv)| *sv == LogSeverity::Error),
            5 => tagged.iter().rposition(|(_, sv)| *sv == LogSeverity::Error),
            _ => None,
        };
        let shown_logs: Vec<(&str, LogSeverity)> = tagged
            .into_iter()
            .enumerate()
            .filter(|(idx, (_, sv))| match self.severity_view {
                0 => true,
                1 => *sv == LogSeverity::Error,
                2 => *sv == LogSeverity::Warning,
                3 => *sv == LogSeverity::Stage,
                4 | 5 => focus.is_some_and(|n| n.abs_diff(*idx) <= 4),
                _ => true,
            })
            .map(|(_, pair)| pair)
            .collect();
        let has_summary_split =
            (!self.targets.is_empty() || self.override_file.is_some()) && !self.log_maximized;
        let header_title = self
            .override_file
            .as_ref()
            .map(|(lbl, _)| lbl.clone())
            .or_else(|| self.active_run_header.clone())
            .unwrap_or_else(|| "执行日志".into());
        let log_bar = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .child(
                Button::new("cicd-severity")
                    .xsmall()
                    .outline()
                    .label(
                        [
                            "全部",
                            "错误",
                            "警告",
                            "子阶段",
                            "首次错误 ±4",
                            "末次错误 ±4",
                        ][self.severity_view],
                    )
                    .tooltip("切换日志筛选，复制仍保留完整日志")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.severity_view = (v.severity_view + 1) % 6;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(header_title),
            )
            .child(div().flex_1())
            .child(
                Button::new("cicd-log-follow")
                    .xsmall()
                    .when(self.log_follow, |b| b.outline())
                    .when(!self.log_follow, |b| b.ghost())
                    .label(if self.log_follow {
                        "跟随中"
                    } else {
                        "自动滚底"
                    })
                    .tooltip("切换日志自动跟随最新行（向上滚动会自动暂停）")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log_follow = !this.log_follow;
                        if this.log_follow {
                            this.log_just_jumped = true;
                            this.scroll_active_to_bottom();
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("cicd-log-bottom")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("arrow-down").size(px(12.)))
                    .label("最新")
                    .tooltip("跳转到最新一行并恢复自动跟随")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log_follow = true;
                        this.log_just_jumped = true;
                        this.scroll_active_to_bottom();
                        let target = if let Some((_, ref path)) = this.override_file {
                            Some((true, None, path.clone()))
                        } else {
                            this.resolved_active_log_source()
                                .map(|(_, stage, path)| (false, Some(stage), path))
                        };
                        if let Some((is_override, stage_opt, path)) = target {
                            let bg = cx.background_spawn(async move {
                                read_log_tail_lines(Path::new(&path), 1500)
                            });
                            cx.spawn(async move |owner, cx| {
                                let res = bg.await;
                                let _ = owner.update(cx, |this, cx| {
                                    if is_override {
                                        this.override_lines = res.unwrap_or_else(|e| {
                                            vec![format!("读取日志失败 · {e}")]
                                        });
                                        rebuild_severities(
                                            &this.override_lines,
                                            &mut this.override_severities,
                                        );
                                    } else {
                                        this.tab_log_lines = res.unwrap_or_else(|_| {
                                            vec![format!(
                                                "读取{}日志失败",
                                                stage_opt.map_or("目标", |s| s.label())
                                            )]
                                        });
                                        rebuild_severities(
                                            &this.tab_log_lines,
                                            &mut this.tab_severities,
                                        );
                                    }
                                    this.scroll_active_to_bottom();
                                    cx.notify();
                                });
                            })
                            .detach();
                        }
                        cx.notify();
                    })),
            )
            .when(has_summary_split, |bar| {
                bar.child(
                    Button::new("cicd-log-taller")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-up").size(px(12.)))
                        .tooltip("增高日志窗口")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(CicdLogEvent::AdjustSummaryHeight(-64.0));
                        })),
                )
                .child(
                    Button::new("cicd-log-shorter")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-down").size(px(12.)))
                        .tooltip("降低日志窗口")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(CicdLogEvent::AdjustSummaryHeight(64.0));
                        })),
                )
            })
            .child(
                Button::new("cicd-max-log")
                    .xsmall()
                    .ghost()
                    .icon(
                        shell::icon(if self.log_maximized {
                            "minimize-2"
                        } else {
                            "maximize-2"
                        })
                        .size(px(12.)),
                    )
                    .tooltip(if self.log_maximized {
                        "还原摘要与日志分栏"
                    } else {
                        "最大化日志窗口"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log_maximized = !this.log_maximized;
                        cx.emit(CicdLogEvent::ToggleMaximize);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("cicd-copy-log")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy").size(px(12.)))
                    .tooltip("复制完整输出")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let lines = if this.override_file.is_some() {
                            &this.override_lines
                        } else if this.log_tab == LogViewTab::Summary {
                            &this.live_logs
                        } else {
                            &this.tab_log_lines
                        };
                        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
                    })),
            )
            .child(
                Button::new("cicd-clear-log")
                    .xsmall()
                    .ghost()
                    .label("清空")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.override_file.is_some() {
                            this.override_lines.clear();
                            this.override_severities.clear();
                        } else if this.log_tab == LogViewTab::Summary {
                            this.live_logs.clear();
                            this.live_severities.clear();
                        } else {
                            this.tab_log_lines.clear();
                            this.tab_severities.clear();
                        }
                        cx.notify();
                    })),
            );

        let t_log = cx.theme();
        let summary_active = self.override_file.is_none() && self.log_tab == LogViewTab::Summary;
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
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.focus_summary(cx);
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
        if let Some((ref lbl, _)) = self.override_file {
            let lbl_text = lbl.clone();
            log_tabs = log_tabs.child(
                h_flex()
                    .id("cicd-log-tab-override")
                    .flex_shrink_0()
                    .h(px(26.))
                    .pl_2()
                    .pr_1()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(t_log.primary.opacity(0.45))
                    .bg(t_log.popover)
                    .shadow_xs()
                    .child(
                        shell::icon("file-text")
                            .size(px(12.))
                            .flex_shrink_0()
                            .text_color(t_log.primary),
                    )
                    .child(
                        div()
                            .max_w(px(260.))
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t_log.foreground)
                            .child(lbl_text),
                    )
                    .child(
                        div()
                            .id("cicd-log-tab-override-close")
                            .flex_shrink_0()
                            .size(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .text_color(t_log.muted_foreground)
                            .hover(|s| s.bg(t_log.muted).text_color(t_log.foreground))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.focus_summary(cx);
                            }))
                            .child(shell::icon("x").size(px(11.))),
                    ),
            );
        }

        let closed_log_items: Vec<(String, String)> = self
            .targets
            .iter()
            .filter(|r| target_has_any_log(r) && !self.open_log_repos.iter().any(|x| x == &r.id))
            .map(|r| (r.id.clone(), r.label.clone()))
            .collect();
        let self_weak = cx.weak_entity();
        let run_cancelled = self
            .active_run_header
            .as_deref()
            .is_some_and(|h| h.ends_with("已中止"));
        for (tidx, open_id) in self.open_log_repos.iter().enumerate() {
            let Some(rec) = self.targets.iter().find(|r| &r.id == open_id) else {
                continue;
            };
            let tab_active = matches!(&self.log_tab, LogViewTab::Repo(id) if id == open_id);
            let pinned_stage = self.repo_log_stages.get(open_id).copied().flatten();
            let resolved_stage = resolve_repo_log_stage(rec, pinned_stage);
            let latest_auto_stage = resolve_repo_log_stage(rec, None).map(|(st, _)| st);
            let current_stage = resolved_stage
                .as_ref()
                .map(|(st, _)| *st)
                .unwrap_or(RepoLogStage::Build);
            let eff_stage = effective_target_stage(rec.stage, self.running, run_cancelled);
            let is_fail = eff_stage == TargetStage::Failed;
            let is_passed = eff_stage == TargetStage::Passed;
            let is_skip = matches!(eff_stage, TargetStage::Skipped | TargetStage::Cancelled);
            let is_live_dot = self.running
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
            let owner_menu = self_weak.clone();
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
                                            let _ = o_auto.update(cx, |lv, cx| {
                                                lv.set_repo_log_stage(&t_auto, None, cx);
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
                                            let _ = o_st.update(cx, |lv, cx| {
                                                lv.set_repo_log_stage(&t_st, Some(st), cx);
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
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.close_repo_log_tab(&tid_close, cx);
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
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_repo_log_tab(&tid_mid, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_repo_log_tab(&tid_select, None, cx);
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

        if !closed_log_items.is_empty() || self.open_log_repos.len() > 1 {
            let owner_mgr = self_weak;
            let closed_list = closed_log_items;
            let has_open = !self.open_log_repos.is_empty();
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
                                            let _ = o_re.update(cx, |lv, cx| {
                                                lv.open_repo_log_tab(&id_re, None, cx);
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
                                        let _ = o_all.update(cx, |lv, cx| {
                                            lv.reopen_all_log_repos(cx);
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
                                        let _ = o_cls.update(cx, |lv, cx| {
                                            lv.close_all_log_repos(cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            );
        }

        let log_el = if shown_logs.is_empty() {
            div()
                .id("cicd-log-scroll")
                .size_full()
                .p_3()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .text_color(cx.theme().muted_foreground)
                .bg(cx.theme().muted.opacity(0.2))
                .child(if self.log_tab == LogViewTab::Summary {
                    "选择仓库目标及源码来源（主检出 / 工作树 / 发布分支 / 挑提交），点击「预演」「仅构建」「仅发布」或「构建并发布」查看实时输出。"
                } else {
                    "当前标签暂无日志输出。"
                })
                .into_any_element()
        } else {
            let owned_logs: Vec<(String, LogSeverity)> = shown_logs
                .into_iter()
                .map(|(line, sv)| (line.to_owned(), sv))
                .collect();
            let count = owned_logs.len();
            if self.log_follow && count > 0 {
                self.uniform_scroll
                    .scroll_to_item(count - 1, ScrollStrategy::Bottom);
            }
            let mono = cx.theme().mono_font_family.clone();
            let danger = cx.theme().danger;
            let warning = cx.theme().warning;
            let success = cx.theme().success;
            let fg = cx.theme().foreground;
            uniform_list("cicd-log-list", count, move |range, _, _| {
                range
                    .map(|ix| {
                        let (ref line, sv) = owned_logs[ix];
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .pr(px(16.))
                            .h(px(18.))
                            .font_family(mono.clone())
                            .text_xs()
                            .line_height(px(18.))
                            .text_color(match sv {
                                LogSeverity::Error => danger,
                                LogSeverity::Warning => warning,
                                LogSeverity::Success => success,
                                _ => fg,
                            })
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(line.clone())
                            .into_any_element()
                    })
                    .collect()
            })
            .track_scroll(&self.uniform_scroll)
            .size_full()
            .bg(cx.theme().muted.opacity(0.2))
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                let dy = ev.delta.pixel_delta(px(18.)).y;
                if dy > px(0.) && this.log_follow {
                    this.log_follow = false;
                    cx.notify();
                }
            }))
            .into_any_element()
        };
        v_flex()
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .child(log_bar)
            .child(log_tabs)
            .child(v_flex().flex_1().min_h_0().w_full().child(log_el))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验日志严重级别分类、滑窗淘汰同步与等长替换重建。
    #[::core::prelude::v1::test]
    fn classify_and_sync_severities_cache() {
        assert_eq!(classify_log_severity("normal line"), LogSeverity::Normal);
        assert_eq!(
            classify_log_severity("[WARN] deprecated flag"),
            LogSeverity::Warning
        );
        assert_eq!(
            classify_log_severity("[步骤失败] exit code 1"),
            LogSeverity::Error
        );
        assert_eq!(
            classify_log_severity("fatal: unable to access"),
            LogSeverity::Error
        );
        assert_eq!(
            classify_log_severity("[子阶段] 构建前端"),
            LogSeverity::Stage
        );
        assert_eq!(classify_log_severity("[PASS] code"), LogSeverity::Success);
        assert_eq!(
            classify_log_severity("[SUCCESS] 步骤执行成功"),
            LogSeverity::Success
        );
        assert_eq!(
            classify_log_severity("[FAIL] data.status 校验失败"),
            LogSeverity::Error
        );
        assert_eq!(
            classify_log_severity("[WARN] 兜底 [PASS] 仍按警告展示"),
            LogSeverity::Warning
        );
        assert_eq!(
            classify_log_severity("field password_hint unchanged"),
            LogSeverity::Normal
        );

        let mut lines = Vec::new();
        let mut cache = Vec::new();
        push_capped_with_severities(
            &mut lines,
            &mut cache,
            vec![
                "hello".to_owned(),
                "warning: x".to_owned(),
                "error: boom".to_owned(),
            ],
            3,
        );
        assert_eq!(
            cache,
            vec![
                LogSeverity::Normal,
                LogSeverity::Warning,
                LogSeverity::Error
            ]
        );

        // 达到上限后继续滑窗淘汰，必须同步更新严重级别而不留陈旧分类。
        push_capped_with_severities(&mut lines, &mut cache, vec!["plain tail".to_owned()], 3);
        assert_eq!(
            lines,
            vec![
                "warning: x".to_owned(),
                "error: boom".to_owned(),
                "plain tail".to_owned()
            ]
        );
        assert_eq!(
            cache,
            vec![
                LogSeverity::Warning,
                LogSeverity::Error,
                LogSeverity::Normal
            ]
        );

        // 等长内容替换后 rebuild_severities 必须完整刷新。
        lines = vec![
            "fatal: replaced".to_owned(),
            "[子阶段] S1".to_owned(),
            "ok".to_owned(),
        ];
        rebuild_severities(&lines, &mut cache);
        assert_eq!(
            cache,
            vec![LogSeverity::Error, LogSeverity::Stage, LogSeverity::Normal]
        );
    }
}
