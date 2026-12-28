//! 工作区级后台快捷命令与真终端会话管理器。
//! 所有通过 Git 快捷栏或单仓终端启动的 PTY 会话均挂载在 `WorkspacePreview` 上，
//! 切标签、切一级视图或收起终端抽屉均不会中断子进程或丢失终端状态。

use super::*;
use gitspace_domain::CheckoutIdentity;
use std::sync::atomic::{AtomicBool, Ordering};

/// 后台命令退出时待还原的生成文件快照槽位。
type GenFilesSlot =
    Arc<std::sync::Mutex<Option<(PathBuf, Vec<String>, std::collections::BTreeSet<String>)>>>;

/// 退出或关闭标签确认弹窗展示的活跃会话摘要。
#[derive(Clone, Debug)]
pub(super) struct ExitSessionSummary {
    /// 简短显示名（如 `dev`、`zsh`、`api`）。
    pub(super) title: String,
    /// 所属仓库或检出短名。
    pub(super) checkout_label: String,
    /// 展示命令或类型说明。
    pub(super) display_cmd: String,
    /// 是否为交互式 Shell 或受管交互终端。
    pub(super) is_shell: bool,
    /// 是否为受管需求服务实例。
    pub(super) is_managed: bool,
}

/// 最多保留的已结束后台会话数（运行中任务永不裁剪）。
const MAX_FINISHED_BG_RUNS: usize = 16;

/// 单次挂载在工作区级别的 PTY 后台命令/交互终端会话。
/// 不实现 `Clone`，确保仅在被真正移除或工作区关闭时触发 `Drop` 回收子进程树。
pub(super) struct BackgroundRun {
    /// 工作区内唯一递增会话编号。
    pub(super) id: u64,
    /// 简短显示名（如 `zsh`、快捷命令名 `dev` 或终端命令首词）。
    pub(super) title: String,
    /// 完整展示命令行。
    pub(super) display_cmd: String,
    /// 所属检出身份（含工作树 `git_dir` 与相对路径）。
    pub(super) checkout: CheckoutIdentity,
    /// 便于在状态栏与下拉菜单展示的检出短名。
    pub(super) checkout_label: String,
    /// 实际执行工作目录。
    pub(super) cwd: PathBuf,
    /// 是否为持久交互式 Shell 会话。
    pub(super) is_shell: bool,
    /// 用于一键重启的原始参数向量（`None` 表示交互式 Shell）。
    pub(super) replay_argv: Option<Vec<String>>,
    /// 共享运行态标志（供 `close_guards` 与无 `App` 引用场景零锁读取）。
    pub(super) running: Arc<AtomicBool>,
    /// 原生 GPUI + PTY 终端视图实体。
    pub(super) terminal: Entity<terminal::TerminalView>,
}

impl BackgroundRun {
    /// 当前会话是否仍在运行（零锁读取共享原子标志）。
    pub(super) fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// 判断当前会话是否为仍在运行中的非交互式命令/服务任务（空闲交互 Shell 不计入忙碌）。
    pub(super) fn is_active_command(&self) -> bool {
        !self.is_shell && self.is_running()
    }

    /// 是否被用户手动中止。
    pub(super) fn is_cancelled(&self, cx: &App) -> bool {
        self.terminal.read(cx).is_cancelled()
    }

    /// 退出码（运行中时为 `None`）。
    pub(super) fn exit_code(&self, cx: &App) -> Option<i32> {
        self.terminal.read(cx).exit_code()
    }

    /// 会话已耗时或总耗时（毫秒）。
    pub(super) fn elapsed_ms(&self, cx: &App) -> u64 {
        self.terminal.read(cx).elapsed_ms()
    }
}

/// 将毫秒耗时格式化为紧凑文本（`<1s` 显示毫秒，`<60s` 显示秒，否则显示分秒）。
pub(super) fn format_bg_elapsed(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

/// 为命令推导简短展示标题。
fn derive_title(explicit: Option<&str>, display_cmd: &str) -> String {
    if let Some(t) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_owned();
    }
    let first = display_cmd.trim();
    if first.chars().count() <= 24 {
        first.to_owned()
    } else {
        format!("{}…", first.chars().take(23).collect::<String>())
    }
}

/// 解析当前默认交互式 Shell 短名。
fn default_shell_title() -> String {
    std::env::var("SHELL")
        .ok()
        .and_then(|s| {
            Path::new(&s)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "zsh".to_owned())
}

impl WorkspacePreview {
    /// 启动一个新的持久交互式 Shell 会话并挂载至工作区级 `bg_runs`。
    pub(super) fn start_terminal_session(
        &mut self,
        checkout: CheckoutIdentity,
        cwd: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let checkout_label = self.repo_short_name(checkout.relative_path.as_path());
        let shell_name = default_shell_title();
        let id = self.next_bg_run_id;
        self.next_bg_run_id = self.next_bg_run_id.saturating_add(1);

        let term_cwd = cwd.clone();
        let toolchain_source = self.workspace_db().ok().zip(self.workspace_key());
        let nowrap = self.ui_state.terminal_nowrap;
        let term_prefs = self.app_prefs.terminal.clone();
        let terminal = cx.new(|cx| {
            terminal::TerminalView::spawn(
                terminal::TerminalSpawnConfig {
                    cwd: term_cwd,
                    argv: None,
                    toolchain_source,
                    gen_files_spec: None,
                    nowrap,
                    prefs: term_prefs,
                },
                cx,
            )
        });
        let running = terminal.read(cx).running_flag();
        let wake = terminal.read(cx).exit_wake();
        let focus = terminal.read(cx).focus_handle();
        let watch = running.clone();

        self.bg_runs.push(BackgroundRun {
            id,
            title: shell_name.clone(),
            display_cmd: shell_name,
            checkout,
            checkout_label,
            cwd,
            is_shell: true,
            replay_argv: None,
            running,
            terminal,
        });
        self.prune_finished_bg_runs();
        self.publish_bg_projection();
        self.spawn_bg_exit_watcher(watch, wake, true, None, w, cx);
        w.focus(&focus, cx);
        cx.notify();
        id
    }

    /// 启动一个新的工作区级后台命令 PTY 会话；若相同 `(cwd, display_cmd)` 已在运行则直接聚焦并复用。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_background_run(
        &mut self,
        title: Option<String>,
        display_cmd: String,
        checkout: CheckoutIdentity,
        cwd: PathBuf,
        argv_or_shell: Result<Vec<String>, String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.start_background_run_inner(
            title,
            display_cmd,
            checkout,
            cwd,
            argv_or_shell,
            None,
            w,
            cx,
        )
    }

    /// 内部后台命令启动实现；`skip_dedup_id` 用于重启时排除正在终止中的旧会话，避免去重竞态吞掉新进程。
    #[allow(clippy::too_many_arguments)]
    fn start_background_run_inner(
        &mut self,
        title: Option<String>,
        display_cmd: String,
        checkout: CheckoutIdentity,
        cwd: PathBuf,
        argv_or_shell: Result<Vec<String>, String>,
        skip_dedup_id: Option<u64>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        if let Some(existing_id) = self
            .bg_runs
            .iter()
            .find(|r| {
                Some(r.id) != skip_dedup_id
                    && r.is_running()
                    && !r.is_shell
                    && r.cwd == cwd
                    && r.display_cmd == display_cmd
            })
            .map(|r| r.id)
        {
            self.receipt = Some("相同命令已在后台运行，已切至实时终端".into());
            self.focus_bg_run(existing_id, w, cx);
            return existing_id;
        }

        let checkout_label = self.repo_short_name(checkout.relative_path.as_path());
        let id = self.next_bg_run_id;
        self.next_bg_run_id = self.next_bg_run_id.saturating_add(1);
        let label = derive_title(title.as_deref(), &display_cmd);

        let spawn_argv = match argv_or_shell {
            Ok(argv) => argv,
            Err(script) => {
                let shell = std::env::var("SHELL")
                    .ok()
                    .filter(|s| Path::new(s).is_file())
                    .unwrap_or_else(|| {
                        #[cfg(target_os = "macos")]
                        {
                            "/bin/zsh".to_owned()
                        }
                        #[cfg(all(unix, not(target_os = "macos")))]
                        {
                            "/bin/sh".to_owned()
                        }
                        #[cfg(windows)]
                        {
                            "cmd.exe".to_owned()
                        }
                    });
                #[cfg(windows)]
                {
                    let is_cmd = Path::new(&shell)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe"));
                    if is_cmd {
                        vec![shell, "/C".to_owned(), script]
                    } else {
                        vec![shell, "-lc".to_owned(), script]
                    }
                }
                #[cfg(not(windows))]
                {
                    vec![shell, "-lc".to_owned(), script]
                }
            }
        };
        let replay_argv = Some(spawn_argv.clone());
        let term_cwd = cwd.clone();
        let ws_ctx = self.workspace_db().ok().zip(self.workspace_key());
        let toolchain_source = ws_ctx.clone();
        let gen_slot: GenFilesSlot = Arc::new(std::sync::Mutex::new(None));
        let gen_files_spec = ws_ctx.map(|(db, key)| {
            (
                db,
                key,
                checkout.relative_path.display().to_string(),
                Arc::clone(&gen_slot),
            )
        });
        let nowrap = self.ui_state.terminal_nowrap;
        let term_prefs = self.app_prefs.terminal.clone();
        let terminal = cx.new(|cx| {
            terminal::TerminalView::spawn(
                terminal::TerminalSpawnConfig {
                    cwd: term_cwd,
                    argv: Some(spawn_argv),
                    toolchain_source,
                    gen_files_spec,
                    nowrap,
                    prefs: term_prefs,
                },
                cx,
            )
        });
        let running = terminal.read(cx).running_flag();
        let wake = terminal.read(cx).exit_wake();
        let focus = terminal.read(cx).focus_handle();
        let watch = running.clone();

        self.bg_runs.push(BackgroundRun {
            id,
            title: label,
            display_cmd,
            checkout,
            checkout_label,
            cwd,
            is_shell: false,
            replay_argv,
            running,
            terminal,
        });
        self.prune_finished_bg_runs();
        self.publish_bg_projection();
        self.spawn_bg_exit_watcher(watch, wake, false, Some(gen_slot), w, cx);
        self.ensure_bg_ticker(w, cx);
        w.focus(&focus, cx);
        cx.notify();
        id
    }

    /// 重启指定会话（先中止旧进程，再按原目录与命令/Shell 启动新会话并聚焦）。
    pub(super) fn restart_background_run(
        &mut self,
        id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((title, display_cmd, checkout, cwd, is_shell, replay_argv)) =
            self.bg_run_by_id(id).map(|r| {
                (
                    r.title.clone(),
                    r.display_cmd.clone(),
                    r.checkout.clone(),
                    r.cwd.clone(),
                    r.is_shell,
                    r.replay_argv.clone(),
                )
            })
        else {
            return;
        };
        if let Some(run) = self.bg_runs.iter().find(|r| r.id == id && r.is_running()) {
            let term = run.terminal.clone();
            term.update(cx, |t, cx| t.terminate(cx));
        }
        let new_id = if is_shell {
            self.start_terminal_session(checkout, cwd, w, cx)
        } else {
            let arg = match replay_argv {
                Some(argv) => Ok(argv),
                None => Err(display_cmd.clone()),
            };
            self.start_background_run_inner(
                Some(title),
                display_cmd,
                checkout,
                cwd,
                arg,
                Some(id),
                w,
                cx,
            )
        };
        if let Some(p) = &mut self.git {
            p.term.active_bg_run = Some(new_id);
            p.term.open = true;
        }
        if let Some(ops) = &mut self.ops {
            if ops.selected_bg_run == Some(id) {
                ops.selected_bg_run = Some(new_id);
            }
            if ops.repo_ops.active_bg_run == Some(id) {
                ops.repo_ops.active_bg_run = Some(new_id);
            }
        }
        cx.notify();
    }

    /// 确保工作区级仅存在一个 1s 刷新定时器，用于更新活跃后台命令耗时与呼吸灯；无活跃命令时自动退出。
    fn ensure_bg_ticker(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.bg_ticker.is_some() || !self.bg_runs.iter().any(BackgroundRun::is_active_command) {
            return;
        }
        let ticker = cx.spawn_in(w, async move |owner, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1000))
                    .await;
                let keep = cx.update(|_, cx| {
                    owner.update(cx, |v, cx| {
                        if v.bg_runs.iter().any(BackgroundRun::is_active_command) {
                            if v.tab_active {
                                cx.notify();
                            }
                            true
                        } else {
                            v.bg_ticker = None;
                            false
                        }
                    })
                });
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        });
        self.bg_ticker = Some(ticker);
    }

    /// 进程退出监听器：运行期间零 UI 通知开销，仅在进程结束后触发一次生成文件还原与视图投影同步。
    fn spawn_bg_exit_watcher(
        &self,
        running: Arc<AtomicBool>,
        exit_wake: Arc<super::terminal::AsyncWakeSignal>,
        _is_shell: bool,
        gen_slot: Option<GenFilesSlot>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(w, async move |owner, cx| {
            let mut seen = 0u64;
            while running.load(Ordering::Acquire) {
                seen = exit_wake.wait_since(seen).await;
            }
            let restored_names = if let Some(slot) = gen_slot
                && let Some((cwd, patterns, pre_dirty)) =
                    slot.lock().ok().and_then(|mut g| g.take())
            {
                cx.background_executor()
                    .spawn(async move {
                        gitspace_workspace::cicd::restore_newly_dirty_generated_paths(
                            &cwd, &patterns, &pre_dirty,
                        )
                    })
                    .await
            } else {
                Vec::new()
            };
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    v.publish_bg_projection();
                    if !restored_names.is_empty() {
                        v.receipt = Some(format!(
                            "命令结束，已自动还原 {} 个构建生成文件：{}",
                            restored_names.len(),
                            restored_names.join("、")
                        ));
                        v.refresh_active_git_background(w, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 裁剪超出上限的最旧已结束记录（运行中任务永不移除）。
    fn prune_finished_bg_runs(&mut self) {
        let mut finished_excess = self
            .bg_runs
            .iter()
            .filter(|r| !r.is_running())
            .count()
            .saturating_sub(MAX_FINISHED_BG_RUNS);
        self.bg_runs.retain(|r| {
            if !r.is_running() && finished_excess > 0 {
                finished_excess -= 1;
                false
            } else {
                true
            }
        });
    }

    /// 手动请求中止指定编号的后台命令或终端会话。
    pub(super) fn stop_background_run(&mut self, id: u64, cx: &mut Context<Self>) {
        let target = self
            .bg_runs
            .iter()
            .find(|r| r.id == id && r.is_running())
            .map(|r| {
                (
                    r.terminal.clone(),
                    r.checkout_label.clone(),
                    r.title.clone(),
                )
            });
        if let Some((term, co_label, title)) = target {
            term.update(cx, |t, cx| t.terminate(cx));
            self.receipt = Some(format!("已发送中止信号：{co_label} · {title}"));
            cx.notify();
        }
    }

    /// 关闭并移除指定后台会话（若仍在运行先发送中止信号），并自动切换到当前检出的下一个会话。
    pub(super) fn close_background_run(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(pos) = self.bg_runs.iter().position(|r| r.id == id) else {
            return;
        };
        let co = self.bg_runs[pos].checkout.clone();
        if self.bg_runs[pos].is_running() {
            let term = self.bg_runs[pos].terminal.clone();
            term.update(cx, |t, cx| t.terminate(cx));
        }
        self.bg_runs.remove(pos);
        if let Some(p) = &mut self.git
            && p.term.active_bg_run == Some(id)
        {
            p.term.active_bg_run = self
                .bg_runs
                .iter()
                .rev()
                .find(|r| Self::same_checkout(&r.checkout, &co))
                .map(|r| r.id);
        }
        self.publish_bg_projection();
        cx.notify();
    }

    /// 清理所有已结束的后台命令记录。
    pub(super) fn clear_finished_bg_runs(&mut self, cx: &mut Context<Self>) {
        self.bg_runs.retain(|r| r.is_running());
        if let Some(p) = &mut self.git
            && let Some(id) = p.term.active_bg_run
            && !self.bg_runs.iter().any(|r| r.id == id)
        {
            p.term.active_bg_run = None;
        }
        self.publish_bg_projection();
        cx.notify();
    }

    /// 清空指定会话当前终端画面与回滚缓冲（不中断运行中的任务）。
    pub(super) fn clear_bg_run_lines(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(term) = self.bg_run_by_id(id).map(|r| r.terminal.clone()) {
            term.update(cx, |t, cx| t.clear_screen(cx));
        }
    }

    /// 切换本工作区所有嵌入式终端的不换行水平滚动模式并持久化偏好。
    pub(super) fn toggle_terminal_nowrap(&mut self, cx: &mut Context<Self>) {
        let next = !self.ui_state.terminal_nowrap;
        self.ui_state.terminal_nowrap = next;
        let terms: Vec<_> = self.bg_runs.iter().map(|r| r.terminal.clone()).collect();
        for term in terms {
            term.update(cx, |t, cx| t.set_nowrap(next, cx));
        }
        self.persist_ui_state(cx);
        self.receipt = Some(if next {
            "终端已切换为不换行模式（触控板左右滑或 Shift+滚轮横向查看）".into()
        } else {
            "终端已切换为自动换行模式".into()
        });
        cx.notify();
    }

    /// 汇总当前工作区退出/关闭标签时会受影响的活跃会话（运行中命令、交互式 Shell 与受管服务实例）。
    pub(super) fn active_exit_sessions(&self) -> Vec<ExitSessionSummary> {
        let mut out = Vec::new();
        for r in &self.bg_runs {
            if r.is_running() {
                out.push(ExitSessionSummary {
                    title: r.title.clone(),
                    checkout_label: r.checkout_label.clone(),
                    display_cmd: r.display_cmd.clone(),
                    is_shell: r.is_shell,
                    is_managed: false,
                });
            }
        }
        if let Some(ops) = &self.ops {
            for v in &ops.live {
                if !v.instance.ended {
                    out.push(ExitSessionSummary {
                        title: v.instance.owner.key.id.clone(),
                        checkout_label: v.instance.owner.repo.clone(),
                        display_cmd: if v.instance.terminal {
                            "受管交互终端".into()
                        } else {
                            "受管常驻服务".into()
                        },
                        is_shell: v.instance.terminal,
                        is_managed: true,
                    });
                }
            }
        }
        out
    }

    /// 将当前运行中的后台命令与交互式 Shell 转换为可持久化的恢复快照（按会话特征去重）。
    pub(super) fn snapshot_bg_sessions_for_exit(&self) -> Vec<gitspace_workspace::SavedBgSession> {
        let mut seen = std::collections::BTreeSet::new();
        let mut saved = Vec::new();
        for r in &self.bg_runs {
            if !r.is_running() {
                continue;
            }
            let cwd_str = r.cwd.display().to_string();
            let dedup_key = (r.is_shell, cwd_str.clone(), r.display_cmd.clone());
            if !seen.insert(dedup_key) {
                continue;
            }
            saved.push(gitspace_workspace::SavedBgSession {
                title: r.title.clone(),
                display_cmd: r.display_cmd.clone(),
                checkout_rel: r.checkout.relative_path.display().to_string(),
                cwd: cwd_str,
                is_shell: r.is_shell,
                replay_argv: r.replay_argv.clone(),
            });
        }
        saved
    }

    /// 退出或关闭前同步落盘（或清空）`saved_bg_sessions`，避免异步任务在进程结束前未写完。
    pub(super) fn persist_saved_bg_sessions_sync(&mut self, save: bool) {
        self.ui_state.saved_bg_sessions = if save {
            self.snapshot_bg_sessions_for_exit()
        } else {
            Vec::new()
        };
        if let (Some(key), Ok(db)) = (self.workspace_key(), self.workspace_db()) {
            let _ = db.save_ui_state(key, &self.ui_state);
        }
    }

    /// 收集当前工作区全部运行中 PTY 的同步终止任务，并取消 CI/CD 及请求停止受管服务实例。
    pub(super) fn take_all_exit_terminate_tasks(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Vec<Box<dyn FnOnce() + Send>> {
        self.cancel_cicd_if_running();
        let mut tasks = Vec::new();
        for r in &self.bg_runs {
            if let Some(t) = r.terminal.read(cx).take_terminate_task() {
                tasks.push(t);
            }
        }
        if let (Some(ops), Some(key), Ok(db)) =
            (&self.ops, self.workspace_key(), self.workspace_db())
        {
            let mut seen_owners = std::collections::BTreeSet::new();
            let mut plans = Vec::new();
            for v in &ops.live {
                if v.instance.ended {
                    continue;
                }
                let owner_key = (v.instance.owner.key.clone(), v.instance.owner.round);
                if seen_owners.insert(owner_key) {
                    let plan = gitspace_application::services::Stop::plan(
                        &ops.live,
                        &v.instance,
                        true,
                        false,
                    );
                    if !plan.selected().is_empty() {
                        plans.push(plan);
                    }
                }
            }
            if !plans.is_empty() {
                tasks.push(Box::new(move || {
                    for plan in plans {
                        let _ = db.stop_instances(key, &plan);
                    }
                }));
            }
        }
        tasks
    }

    /// 根据保存的会话条目恢复工作目录与 `CheckoutIdentity`，仅允许落在当前工作区根内。
    fn resolve_saved_session_checkout(
        &self,
        item: &gitspace_workspace::SavedBgSession,
    ) -> Option<(CheckoutIdentity, PathBuf)> {
        let prof = self.session.profile.as_ref()?;
        let ws_root = prof.workspace.root.path.canonicalize().ok()?;
        let raw_cwd = PathBuf::from(&item.cwd);
        let cwd = if raw_cwd.is_absolute() {
            raw_cwd
        } else {
            prof.workspace.root.path.join(&item.checkout_rel)
        };
        let cwd_canon = cwd.canonicalize().ok()?;
        if !cwd_canon.starts_with(&ws_root) || !cwd_canon.is_dir() {
            return None;
        }
        let rel = cwd_canon
            .strip_prefix(&ws_root)
            .ok()
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| PathBuf::from(&item.checkout_rel));
        if let Some(existing) = prof
            .repositories
            .iter()
            .find(|co| co.relative_path == rel || co.relative_path == Path::new(&item.checkout_rel))
        {
            return Some((existing.clone(), cwd_canon));
        }
        let git_dir = gitspace_workspace::resolve_git_dir(&cwd_canon).ok()?;
        let matching_repo = prof
            .repositories
            .iter()
            .find(|co| {
                cwd_canon.starts_with(prof.workspace.root.path.join(&co.relative_path))
                    || git_dir
                        .canonicalize()
                        .ok()
                        .is_some_and(|gd| gd == co.repo.common.path)
            })
            .or_else(|| {
                prof.repositories
                    .iter()
                    .find(|co| rel.starts_with(&co.relative_path))
            })?;
        Some((
            CheckoutIdentity {
                repo: matching_repo.repo.clone(),
                relative_path: rel,
                git_dir,
            },
            cwd_canon,
        ))
    }

    /// 恢复单条保存的服务或终端会话并从待恢复列表中移除。
    pub(super) fn restore_saved_bg_session(
        &mut self,
        idx: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.ui_state.saved_bg_sessions.get(idx).cloned() else {
            return;
        };
        let Some((checkout, cwd)) = self.resolve_saved_session_checkout(&item) else {
            self.error = Some(format!(
                "无法恢复「{}」：原目录不存在或超出当前工作区范围（{}）",
                item.title, item.cwd
            ));
            cx.notify();
            return;
        };
        let id = if item.is_shell {
            self.start_terminal_session(checkout, cwd, w, cx)
        } else {
            let arg = match item.replay_argv.clone() {
                Some(argv) if !argv.is_empty() => Ok(argv),
                _ => Err(item.display_cmd.clone()),
            };
            self.start_background_run(
                Some(item.title.clone()),
                item.display_cmd,
                checkout,
                cwd,
                arg,
                w,
                cx,
            )
        };
        self.ui_state.saved_bg_sessions.remove(idx);
        self.persist_ui_state(cx);
        if let Some(ops) = &mut self.ops {
            ops.selected_bg_run = Some(id);
            ops.repo_ops.active_bg_run = Some(id);
        }
        self.receipt = Some(format!("已恢复会话 · {}", item.title));
        cx.notify();
    }

    /// 一键恢复全部保存的服务与终端会话，跳过已失效目录并保留错误提示。
    pub(super) fn restore_all_saved_bg_sessions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let items = std::mem::take(&mut self.ui_state.saved_bg_sessions);
        if items.is_empty() {
            return;
        }
        let mut restored = 0usize;
        let mut failed = Vec::new();
        let mut last_id = None;
        for item in items {
            let Some((checkout, cwd)) = self.resolve_saved_session_checkout(&item) else {
                failed.push(item.title.clone());
                self.ui_state.saved_bg_sessions.push(item);
                continue;
            };
            let id = if item.is_shell {
                self.start_terminal_session(checkout, cwd, w, cx)
            } else {
                let arg = match item.replay_argv.clone() {
                    Some(argv) if !argv.is_empty() => Ok(argv),
                    _ => Err(item.display_cmd.clone()),
                };
                self.start_background_run(
                    Some(item.title.clone()),
                    item.display_cmd,
                    checkout,
                    cwd,
                    arg,
                    w,
                    cx,
                )
            };
            restored += 1;
            last_id = Some(id);
        }
        self.persist_ui_state(cx);
        if let (Some(id), Some(ops)) = (last_id, &mut self.ops) {
            ops.selected_bg_run = Some(id);
            ops.repo_ops.active_bg_run = Some(id);
        }
        if !failed.is_empty() {
            self.error = Some(format!(
                "已恢复 {restored} 项，{} 项因目录失效未恢复：{}",
                failed.len(),
                failed.join("、")
            ));
        } else if restored > 0 {
            self.receipt = Some(format!("已恢复全部 {restored} 项服务与终端会话"));
        }
        cx.notify();
    }

    /// 移除单条待恢复会话快照。
    pub(super) fn dismiss_saved_bg_session(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.ui_state.saved_bg_sessions.len() {
            self.ui_state.saved_bg_sessions.remove(idx);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 清空全部待恢复会话快照。
    pub(super) fn clear_saved_bg_sessions(&mut self, cx: &mut Context<Self>) {
        if !self.ui_state.saved_bg_sessions.is_empty() {
            self.ui_state.saved_bg_sessions.clear();
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 统计仍在运行的后台快捷命令/服务数量（不含空闲交互终端 Shell）。
    pub(super) fn running_bg_count(&self) -> usize {
        self.bg_runs
            .iter()
            .filter(|r| r.is_active_command())
            .count()
    }

    /// 统计当前打开且仍存活的交互式 Shell 终端数量。
    pub(super) fn open_shell_count(&self) -> usize {
        self.bg_runs
            .iter()
            .filter(|r| r.is_shell && r.is_running())
            .count()
    }

    /// 按编号查询后台会话。
    pub(super) fn bg_run_by_id(&self, id: u64) -> Option<&BackgroundRun> {
        self.bg_runs.iter().find(|r| r.id == id)
    }

    /// 查找指定检出当前正在运行的最新后台命令/服务会话。
    pub(super) fn running_bg_for_checkout(&self, co: &CheckoutIdentity) -> Option<&BackgroundRun> {
        self.bg_runs
            .iter()
            .rev()
            .find(|r| r.is_active_command() && Self::same_checkout(&r.checkout, co))
    }

    /// 查找指定检出对应的优先会话（优先运行中，其次最新已结束）。
    pub(super) fn latest_bg_for_checkout(&self, co: &CheckoutIdentity) -> Option<&BackgroundRun> {
        self.running_bg_for_checkout(co).or_else(|| {
            self.bg_runs
                .iter()
                .rev()
                .find(|r| Self::same_checkout(&r.checkout, co))
        })
    }

    /// 跳转至指定后台会话所属的 Git 标签并展开底部真终端并聚焦。
    pub(super) fn focus_bg_run(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        let Some((checkout, focus)) = self
            .bg_run_by_id(id)
            .map(|r| (r.checkout.clone(), r.terminal.read(cx).focus_handle()))
        else {
            return;
        };
        let same_active = self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &checkout));
        if same_active {
            if let Some(p) = &mut self.git {
                p.term.active_bg_run = Some(id);
                p.term.open = true;
            }
            w.focus(&focus, cx);
            self.set_active_view(PrimaryView::Git, cx);
            cx.notify();
            return;
        }
        self.pending_bg_run = Some(id);
        self.set_active_view(PrimaryView::Git, cx);
        let q = self.query_for_checkout(checkout);
        self.open_or_switch_git(q, w, cx);
    }

    /// 渲染窗口底部状态栏中的后台命令状态胶囊（点击展开全部运行中/最近任务并支持一键跳转或停止）。
    pub(super) fn render_bg_status_pill(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.bg_runs.is_empty() {
            return None;
        }
        let running_count = self.running_bg_count();
        let total = self.bg_runs.len();
        struct StatusEntry {
            id: u64,
            is_shell: bool,
            active_cmd: bool,
            running: bool,
            co_label: String,
            title: String,
            exit_code: Option<i32>,
            cancelled: bool,
            elapsed_ms: u64,
        }
        let mut items: Vec<StatusEntry> = self
            .bg_runs
            .iter()
            .map(|r| StatusEntry {
                id: r.id,
                is_shell: r.is_shell,
                active_cmd: r.is_active_command(),
                running: r.is_running(),
                co_label: r.checkout_label.clone(),
                title: r.title.clone(),
                exit_code: r.exit_code(cx),
                cancelled: r.is_cancelled(cx),
                elapsed_ms: r.elapsed_ms(cx),
            })
            .collect();
        // 活跃命令置顶，其次已就绪终端，最后历史会话。
        items.sort_by(|a, b| {
            b.active_cmd
                .cmp(&a.active_cmd)
                .then_with(|| b.running.cmp(&a.running))
                .then_with(|| b.id.cmp(&a.id))
        });
        let has_finished = items.iter().any(|it| !it.running);
        let owner = cx.weak_entity();
        let pill_label = if running_count > 0 {
            format!("后台运行 {running_count}")
        } else {
            format!("终端记录 {total}")
        };
        let mut btn = Button::new("status-bg-jobs")
            .xsmall()
            .h(px(20.))
            .when(running_count > 0, |b| b.outline())
            .when(running_count == 0, |b| b.ghost())
            .label(pill_label)
            .tooltip("查看、跳转或中止后台运行的快捷命令与终端会话");
        if running_count > 0 {
            btn = btn.icon(shell::icon("terminal").size(px(12.)));
        } else {
            btn = btn.icon(shell::icon("clock-arrow-left").size(px(12.)));
        }
        let menu_el = btn.dropdown_menu(move |mut menu, _, _| {
            for item in &items {
                let status = if item.active_cmd {
                    format!("运行中 {}", format_bg_elapsed(item.elapsed_ms))
                } else if item.is_shell && item.running {
                    "终端就绪".into()
                } else if item.cancelled {
                    "已中止".into()
                } else {
                    match item.exit_code {
                        Some(0) => "退出 0".into(),
                        Some(c) => format!("退出 {c}"),
                        None => "已结束".into(),
                    }
                };
                let o_focus = owner.clone();
                let focus_id = item.id;
                menu = menu.item(
                    PopupMenuItem::new(format!("[{status}] {} · {}", item.co_label, item.title))
                        .icon(shell::menu_icon("terminal"))
                        .on_click(move |_, w, cx| {
                            let _ = o_focus.update(cx, |v, cx| {
                                v.focus_bg_run(focus_id, w, cx);
                            });
                        }),
                );
                if item.active_cmd {
                    let o_stop = owner.clone();
                    let stop_id = item.id;
                    menu = menu.item(
                        PopupMenuItem::new(format!(
                            "    停止 · {} / {}",
                            item.co_label, item.title
                        ))
                        .icon(shell::menu_icon("x"))
                        .on_click(move |_, _, cx| {
                            let _ = o_stop.update(cx, |v, cx| {
                                v.stop_background_run(stop_id, cx);
                            });
                        }),
                    );
                }
            }
            if has_finished {
                let o_clr = owner.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new("清理已结束记录")
                        .icon(shell::menu_icon("trash"))
                        .on_click(move |_, _, cx| {
                            let _ = o_clr.update(cx, |v, cx| {
                                v.clear_finished_bg_runs(cx);
                            });
                        }),
                );
            }
            menu
        });
        let wrapper = h_flex()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .when(running_count > 0, |el| {
                el.child(shell::static_dot(cx.theme().success))
            })
            .child(menu_el);
        Some(wrapper.into_any_element())
    }
}
