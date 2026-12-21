//! 工作区级后台快捷命令与终端会话管理器。
//! 所有通过 Git 快捷栏或单仓终端启动的进程均挂载在 `WorkspacePreview` 上，
//! 切标签、切一级视图或收起终端抽屉均不会中断或丢失实时日志。

use super::*;
use gitspace_domain::CheckoutIdentity;
use gitspace_workspace::LiveLogBuffer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 后台日志缓冲最大保留行数。
const MAX_BG_LOG_LINES: usize = 600;
/// 最多保留的已结束后台会话数（运行中任务永不裁剪）。
const MAX_FINISHED_BG_RUNS: usize = 16;

/// 单次挂载在工作区级别的后台命令/终端会话。
/// 不实现 `Clone`，确保仅在被真正移除或工作区关闭时触发 `Drop` 回收子进程。
pub(super) struct BackgroundRun {
    /// 工作区内唯一递增会话编号。
    pub(super) id: u64,
    /// 简短显示名（如快捷命令名 `dev` 或终端命令首词）。
    pub(super) title: String,
    /// 完整展示命令行。
    pub(super) display_cmd: String,
    /// 所属检出身份（含工作树 `git_dir` 与相对路径）。
    pub(super) checkout: CheckoutIdentity,
    /// 便于在状态栏与下拉菜单展示的检出短名。
    pub(super) checkout_label: String,
    /// 实际执行工作目录。
    pub(super) cwd: PathBuf,
    /// 后台子进程交互式标准输入句柄。
    pub(super) stdin: Arc<gitspace_workspace::LiveStdinHandle>,
    /// 当前尚未以换行结束的实时行（如交互提示或即时回显）。
    pub(super) partial_line: String,
    /// UI 线程展示用的有界日志行快照。
    pub(super) lines: Vec<String>,
    /// 上次同步的 `live.revision()`。
    pub(super) last_rev: usize,
    /// 优雅中止令牌。
    pub(super) cancel: Arc<AtomicBool>,
    /// 是否仍在运行。
    pub(super) running: bool,
    /// 退出码（运行中或异常终止时为 `None`）。
    pub(super) exit_code: Option<i32>,
    /// 已耗时或总耗时（毫秒）。
    pub(super) elapsed_ms: u64,
    /// 是否被用户手动中止。
    pub(super) cancelled: bool,
    /// 启动失败错误信息。
    pub(super) error: Option<String>,
}

impl Drop for BackgroundRun {
    fn drop(&mut self) {
        if self.running {
            self.cancel.store(true, Ordering::Relaxed);
        }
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

impl WorkspacePreview {
    /// 启动一个新的工作区级后台命令/终端会话；若相同 `(cwd, display_cmd)` 已在运行则直接聚焦并复用。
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
        if let Some(existing_id) = self
            .bg_runs
            .iter()
            .find(|r| r.running && r.cwd == cwd && r.display_cmd == display_cmd)
            .map(|r| r.id)
        {
            self.receipt = Some("相同命令已在后台运行，已切至实时日志".into());
            self.focus_bg_run(existing_id, w, cx);
            return existing_id;
        }

        let toolchain = self.load_workspace_toolchain();
        let checkout_label = self.repo_short_name(checkout.relative_path.as_path());
        let id = self.next_bg_run_id;
        self.next_bg_run_id = self.next_bg_run_id.saturating_add(1);

        let live = LiveLogBuffer::new(400);
        let live_bg = live.clone();
        let live_poll = live.clone();
        let stdin = gitspace_workspace::LiveStdinHandle::new();
        let stdin_bg = stdin.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let started = Instant::now();
        let header = format!("$ {display_cmd}");
        let label = derive_title(title.as_deref(), &display_cmd);

        self.bg_runs.push(BackgroundRun {
            id,
            title: label,
            display_cmd,
            checkout,
            checkout_label,
            cwd: cwd.clone(),
            stdin,
            partial_line: String::new(),
            lines: vec![header.clone()],
            last_rev: 0,
            cancel,
            running: true,
            exit_code: None,
            elapsed_ms: 0,
            cancelled: false,
            error: None,
        });
        self.prune_finished_bg_runs();
        cx.notify();

        let task = cx.background_spawn(async move {
            match argv_or_shell {
                Ok(argv) => gitspace_workspace::run_repo_command_with_stdin(
                    &cwd,
                    &argv,
                    &toolchain,
                    None,
                    Some(&cancel_bg),
                    Some(&live_bg),
                    Some(&stdin_bg),
                ),
                Err(script) => gitspace_workspace::run_shell_command_with_stdin(
                    &cwd,
                    &script,
                    &toolchain,
                    Some(&cancel_bg),
                    Some(&live_bg),
                    Some(&stdin_bg),
                ),
            }
        });

        let header_done = header.clone();
        // 120ms 后台轮询：无论当前位于哪个 Git 标签或一级视图，都持续同步实时日志。
        cx.spawn_in(w, async move |owner, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let rev = live_poll.revision();
                let keep = cx.update(|_, cx| {
                    owner.update(cx, |v, cx| {
                        let Some(run) = v.bg_runs.iter_mut().find(|r| r.id == id) else {
                            return false;
                        };
                        if !run.running {
                            return false;
                        }
                        run.elapsed_ms = started.elapsed().as_millis() as u64;
                        let mut grew = false;
                        if rev != run.last_rev {
                            let (chunk, partial, _) = live_poll.snapshot_with_partial();
                            let mut next_lines = Vec::with_capacity(chunk.len() + 1);
                            next_lines.push(header.clone());
                            next_lines.extend(chunk);
                            if next_lines.len() > MAX_BG_LOG_LINES {
                                let drop_n = next_lines.len() - MAX_BG_LOG_LINES;
                                next_lines.drain(..drop_n);
                            }
                            run.lines = next_lines;
                            run.partial_line = partial;
                            run.last_rev = rev;
                            grew = true;
                        }
                        let viewing = v.active_view == PrimaryView::Git
                            && v.git
                                .as_ref()
                                .is_some_and(|p| p.term_open && p.active_bg_run == Some(id));
                        if viewing
                            && grew
                            && let Some(p) = &v.git
                        {
                            p.term_scroll.scroll_to_bottom();
                        }
                        if viewing || grew {
                            cx.notify();
                        }
                        true
                    })
                });
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(run) = v.bg_runs.iter_mut().find(|r| r.id == id) {
                        run.running = false;
                        run.partial_line.clear();
                        match res {
                            Ok(out) => {
                                let mut final_lines = Vec::with_capacity(out.lines.len() + 2);
                                final_lines.push(header_done.clone());
                                final_lines.extend(out.lines);
                                if out.cancelled {
                                    final_lines.push("（已手动中止）".into());
                                } else if final_lines.len() == 1 {
                                    final_lines.push(format!(
                                        "（退出码 {}，无输出）",
                                        out.exit_code.unwrap_or(-1)
                                    ));
                                }
                                if final_lines.len() > MAX_BG_LOG_LINES {
                                    let drop_n = final_lines.len() - MAX_BG_LOG_LINES;
                                    final_lines.drain(..drop_n);
                                }
                                run.lines = final_lines;
                                run.exit_code = out.exit_code;
                                run.elapsed_ms = out.elapsed_ms;
                                run.cancelled = out.cancelled;
                            }
                            Err(e) => {
                                run.exit_code = Some(-1);
                                run.elapsed_ms = started.elapsed().as_millis() as u64;
                                run.error = Some(e.to_string());
                                run.lines.push(format!("执行失败 · {e}"));
                            }
                        }
                    }
                    if v.git
                        .as_ref()
                        .is_some_and(|p| p.term_open && p.active_bg_run == Some(id))
                        && let Some(p) = &v.git
                    {
                        p.term_scroll.scroll_to_bottom();
                    }
                    cx.notify();
                });
            });
        })
        .detach();

        id
    }

    /// 裁剪超出上限的最旧已结束记录（运行中任务永不移除）。
    fn prune_finished_bg_runs(&mut self) {
        let mut finished_excess = self
            .bg_runs
            .iter()
            .filter(|r| !r.running)
            .count()
            .saturating_sub(MAX_FINISHED_BG_RUNS);
        self.bg_runs.retain(|r| {
            if !r.running && finished_excess > 0 {
                finished_excess -= 1;
                false
            } else {
                true
            }
        });
    }

    /// 向运行中的指定后台会话标准输入直接写入字节（键盘输入或粘贴文本）。
    pub(super) fn write_bg_run_stdin(&mut self, id: u64, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(run) = self.bg_runs.iter().find(|r| r.id == id && r.running)
            && let Err(e) = run.stdin.write_bytes(bytes)
        {
            self.error = Some(format!("写入终端输入失败 · {e}"));
            cx.notify();
        }
    }

    /// 手动请求中止指定编号的后台命令。
    pub(super) fn stop_background_run(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(run) = self.bg_runs.iter_mut().find(|r| r.id == id && r.running) {
            run.cancel.store(true, Ordering::Relaxed);
            self.receipt = Some(format!(
                "已发送中止信号：{} · {}",
                run.checkout_label, run.title
            ));
            cx.notify();
        }
    }

    /// 清理所有已结束的后台命令记录。
    pub(super) fn clear_finished_bg_runs(&mut self, cx: &mut Context<Self>) {
        self.bg_runs.retain(|r| r.running);
        if let Some(p) = &mut self.git
            && let Some(id) = p.active_bg_run
            && !self.bg_runs.iter().any(|r| r.id == id)
        {
            p.active_bg_run = None;
        }
        cx.notify();
    }

    /// 清空指定会话当前缓冲的显示日志行（不中断运行中的任务）。
    pub(super) fn clear_bg_run_lines(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(run) = self.bg_runs.iter_mut().find(|r| r.id == id) {
            run.lines.clear();
            cx.notify();
        }
    }

    /// 统计仍在运行的后台快捷命令/终端数量。
    pub(super) fn running_bg_count(&self) -> usize {
        self.bg_runs.iter().filter(|r| r.running).count()
    }

    /// 按编号查询后台会话。
    pub(super) fn bg_run_by_id(&self, id: u64) -> Option<&BackgroundRun> {
        self.bg_runs.iter().find(|r| r.id == id)
    }

    /// 查找指定检出当前正在运行的最新后台会话。
    pub(super) fn running_bg_for_checkout(&self, co: &CheckoutIdentity) -> Option<&BackgroundRun> {
        self.bg_runs
            .iter()
            .rev()
            .find(|r| r.running && Self::same_checkout(&r.checkout, co))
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

    /// 跳转至指定后台会话所属的 Git 标签并展开底部终端实时日志。
    pub(super) fn focus_bg_run(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        let Some(checkout) = self.bg_run_by_id(id).map(|r| r.checkout.clone()) else {
            return;
        };
        let same_active = self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &checkout));
        if same_active {
            let focus = self.git.as_ref().map(|p| p.term_focus.clone());
            if let Some(p) = &mut self.git {
                p.active_bg_run = Some(id);
                p.term_open = true;
                p.term_scroll.scroll_to_bottom();
            }
            if let Some(fh) = focus {
                w.focus(&fh, cx);
            }
            self.set_active_view(PrimaryView::Git, cx);
            cx.notify();
            return;
        }
        self.pending_bg_run = Some(id);
        self.set_active_view(PrimaryView::Git, cx);
        self.open_or_switch_git(git::Query::new(checkout), w, cx);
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
                running: r.running,
                co_label: r.checkout_label.clone(),
                title: r.title.clone(),
                exit_code: r.exit_code,
                cancelled: r.cancelled,
                elapsed_ms: r.elapsed_ms,
            })
            .collect();
        // 运行中任务置顶，同组按新到旧排序。
        items.sort_by(|a, b| b.running.cmp(&a.running).then_with(|| b.id.cmp(&a.id)));
        let has_finished = items.iter().any(|it| !it.running);
        let owner = cx.weak_entity();
        let pill_label = if running_count > 0 {
            format!("后台运行 {running_count}")
        } else {
            format!("终端记录 {total}")
        };
        let mut btn = Button::new("status-bg-jobs")
            .xsmall()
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
                let status = if item.running {
                    format!("运行中 {}", format_bg_elapsed(item.elapsed_ms))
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
                        .icon(shell::icon("terminal"))
                        .on_click(move |_, w, cx| {
                            let _ = o_focus.update(cx, |v, cx| {
                                v.focus_bg_run(focus_id, w, cx);
                            });
                        }),
                );
                if item.running {
                    let o_stop = owner.clone();
                    let stop_id = item.id;
                    menu = menu.item(
                        PopupMenuItem::new(format!(
                            "    停止 · {} / {}",
                            item.co_label, item.title
                        ))
                        .icon(shell::icon("x"))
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
                        .icon(shell::icon("trash"))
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
                el.child(shell::pulse_dot("status-bg-dot", cx.theme().success))
            })
            .child(menu_el);
        Some(wrapper.into_any_element())
    }
}
