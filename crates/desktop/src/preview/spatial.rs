//! 空间工作台核心部件：顶部灵动状态胶囊、侧滑活动中心抽屉、Raycast 风格悬浮命令中心与多仓 Bento 总览卡片墙。
//! 所有展示数据均来自当前工作区会话与既有异步缓存，不在渲染路径发起任何同步 Git 子进程。

use super::*;
use gitspace_workspace::{TargetStage, format_bytes};
use gpui_kit::component::{
    input::{Input, InputEvent, InputState},
    progress::ProgressCircle,
    shimmer::ShimmerText,
};
use std::rc::Rc;

/// 壳层统一管理的原生右侧滑出抽屉类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawerKind {
    /// 空间活动中心（CI/CD 进度、后台会话、待审批与最近通知）。
    Activity,
    /// CI/CD 运行历史记录。
    CicdHistory,
    /// 当前环境部署服务器详情。
    CicdServer,
    /// 远端服务器快捷运维工作台。
    RemoteOps,
}

/// 顶部灵动状态胶囊使用的轻量只读状态快照。
#[derive(Clone, Debug, Default)]
pub(super) struct IslandSnapshot {
    /// 当前工作区简称。
    pub(super) workspace: String,
    /// 空闲态显示的简洁上下文（如当前分支名或仓库数量）。
    pub(super) context: String,
    /// CI/CD 是否正在执行。
    pub(super) cicd_running: bool,
    /// 当前 CI/CD 活跃阶段标签。
    pub(super) cicd_stage: Option<String>,
    /// CI/CD 已完成目标数。
    pub(super) cicd_done: usize,
    /// CI/CD 本次总目标数。
    pub(super) cicd_total: usize,
    /// 正在执行的读写通道标签。
    pub(super) active_task: Option<String>,
    /// 后台运行中的服务或终端数量。
    pub(super) bg_running: usize,
    /// 当前工作区待审批的 MCP 请求数。
    pub(super) pending_approvals: usize,
    /// 当前是否存在未处理的错误。
    pub(super) has_error: bool,
}

/// 渲染嵌于标题栏的物理弹簧变形灵动状态胶囊（点击打开右侧空间活动中心抽屉，支持配置宽度档位）。
pub(super) fn render_dynamic_island(
    snap: &IslandSnapshot,
    window: &mut Window,
    cx: &mut App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let base_w = shell::island_width_px();
    let target_w = if snap.cicd_running {
        (base_w + 36.0).min(390.0)
    } else if snap.active_task.is_some() || snap.pending_approvals > 0 {
        (base_w + 16.0).min(370.0)
    } else {
        base_w
    };
    let w = shell::spring_f32("dynamic-island-w", target_w, 280, 0.84, 0.5, window, cx);
    let t = cx.theme();
    let dark = t.is_dark();
    let border_color = if snap.cicd_running {
        t.primary.opacity(0.45)
    } else if snap.pending_approvals > 0 || snap.has_error {
        t.danger.opacity(0.42)
    } else if snap.bg_running > 0 {
        t.success.opacity(0.40)
    } else if dark {
        rgba(0xffffff1a).into()
    } else {
        t.border.opacity(0.85)
    };
    let bg_color = if snap.cicd_running {
        t.primary.opacity(if dark { 0.16 } else { 0.08 })
    } else if snap.pending_approvals > 0 || snap.has_error {
        t.danger.opacity(if dark { 0.15 } else { 0.08 })
    } else {
        shell::glass_surface(cx)
    };

    let mut capsule = h_flex()
        .id("dynamic-status-island")
        .w(px(w))
        .h(px(26.))
        .px_2p5()
        .gap_1p5()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded_full()
        .border_1()
        .border_color(border_color)
        .bg(bg_color)
        .shadow_xs()
        .cursor_pointer()
        .hover(|s| s.border_color(t.primary.opacity(0.55)))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, w, cx| on_click(w, cx))
        .tooltip(|w, cx| Tooltip::new("打开空间活动中心（任务、服务、审批与通知）").build(w, cx));

    if snap.cicd_running {
        let pct = if snap.cicd_total > 0 {
            (snap.cicd_done as f32 / snap.cicd_total as f32) * 100.0
        } else {
            0.0
        };
        let label = snap
            .cicd_stage
            .clone()
            .unwrap_or_else(|| "CI/CD 执行中".into());
        capsule = capsule
            .child(
                ProgressCircle::new("island-cicd-prog")
                    .small()
                    .color(t.primary)
                    .loading(snap.cicd_total == 0)
                    .value(pct),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.primary)
                    .child(ShimmerText::new(label)),
            )
            .when(snap.cicd_total > 0, |c| {
                c.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .font_family(t.mono_font_family.clone())
                        .text_color(t.primary)
                        .child(format!("{}/{}", snap.cicd_done, snap.cicd_total)),
                )
            });
    } else if let Some(task) = &snap.active_task {
        capsule = capsule.child(Spinner::new().xsmall()).child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(t.primary)
                .child(ShimmerText::new(format!("{task}…"))),
        );
    } else if snap.pending_approvals > 0 {
        capsule = capsule
            .child(shell::pulse_dot("island-mcp-dot", t.danger))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.danger)
                    .child(format!("待审批 {} 项 · 点击处理", snap.pending_approvals)),
            );
    } else if snap.bg_running > 0 {
        capsule = capsule
            .child(shell::pulse_dot("island-bg-dot", t.success))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(t.foreground)
                    .child(format!("后台运行 {} 项", snap.bg_running)),
            );
    } else {
        let dot_color = if snap.has_error {
            t.danger
        } else {
            t.success.opacity(0.85)
        };
        let label = if snap.workspace.is_empty() {
            "GitSpace".to_owned()
        } else if snap.context.is_empty() {
            snap.workspace.clone()
        } else {
            format!("{} · {}", snap.workspace, snap.context)
        };
        capsule = capsule
            .child(
                div()
                    .size(px(6.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(dot_color),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(if snap.has_error {
                        t.danger
                    } else {
                        t.muted_foreground
                    })
                    .child(label),
            );
    }
    capsule.into_any_element()
}

/// 悬浮命令中心可执行动作类型。
#[derive(Clone, Debug)]
pub(super) enum CommandAction {
    /// 切换或加载已登记工作区。
    SwitchWorkspace(WorkspaceKey),
    /// 弹出选择目录以登记新工作区。
    ChooseWorkspaceDir,
    /// 重新扫描全局工作区登记表。
    ReloadCatalog,
    /// 切换当前工作区一级视图。
    OpenView(PrimaryView),
    /// 直达 CI/CD 流水线（可选指定环境下标）。
    OpenCicd(Option<usize>),
    /// 在 Git 视图打开指定仓库。
    OpenRepoGit(gitspace_domain::CheckoutIdentity),
    /// 在运维「仓库命令」打开指定仓库。
    OpenRepoOps { rel: String, cwd: PathBuf },
    /// 触发当前 Git 快速拉取或获取。
    TriggerGitAction(bool),
    /// 打开 Git 原生命令面板或文件定位面板。
    OpenGitPalette(bool),
    /// 切换深浅外观主题。
    ToggleTheme,
    /// 切换窗口毛玻璃半透明外框材质。
    ToggleVibrancy,
    /// 收起或展开当前视图主侧栏。
    ToggleSidebar,
    /// 打开右侧空间活动中心抽屉。
    OpenActivitySheet,
}

/// 命令中心单条检索条目。
#[derive(Clone, Debug)]
pub(super) struct CommandEntry {
    /// 分组标题。
    pub(super) group: &'static str,
    /// 主标题。
    pub(super) label: String,
    /// 辅助路径或说明。
    pub(super) subtitle: String,
    /// 1.5px 线性 SVG 图标名。
    pub(super) icon: &'static str,
    /// 快捷键提示文本。
    pub(super) shortcut: &'static str,
    /// 用于模糊匹配的小写检索关键字。
    pub(super) keywords: String,
    /// 确认后执行的动作。
    pub(super) action: CommandAction,
}

/// 驻留在窗口壳层 `AppShell` 上的 Raycast 风格悬浮命令中心状态。
pub(super) struct CommandCenter {
    /// 顶部搜索框输入状态。
    pub(super) input: Entity<InputState>,
    /// 当前高亮候选下标。
    pub(super) selected: usize,
    /// 是否以「工作区切换」优先排序（`⌘T` 模式）。
    pub(super) workspace_first: bool,
    /// 监听输入变更以自动将高亮重置到首项。
    _sub: Subscription,
}

impl CommandCenter {
    /// 创建命令中心状态并立即订阅输入变更。
    pub(super) fn new(
        workspace_first: bool,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let placeholder = if workspace_first {
            "搜索工作区、仓库、视图或命令…"
        } else {
            "输入命令、仓库、分支、CI/CD 环境或工作区…"
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let _sub = cx.subscribe(&input, |shell, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                shell.reset_command_center_selection(cx);
            }
        });
        Self {
            input,
            selected: 0,
            workspace_first,
            _sub,
        }
    }

    /// 聚焦命令中心搜索输入框。
    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }
}

/// 根据当前查询文本过滤并截断命令条目，保持高亮与键盘直达流畅。
pub(super) fn filter_commands(entries: Vec<CommandEntry>, query: &str) -> Vec<CommandEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return entries.into_iter().take(48).collect();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    entries
        .into_iter()
        .filter(|e| {
            let hay = format!("{} {} {} {}", e.group, e.label, e.subtitle, e.keywords)
                .to_ascii_lowercase();
            tokens.iter().all(|tok| hay.contains(tok))
        })
        .take(48)
        .collect()
}

/// 渲染悬浮在窗口顶部的磨砂 Raycast 风格命令中心（配合 `Presence` 双向动画）。
pub(super) fn render_command_center_overlay(
    center: &CommandCenter,
    entries: Vec<CommandEntry>,
    progress: f32,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) -> AnyElement {
    let _ = window;
    let query = center.input.read(cx).value().to_string();
    let filtered = filter_commands(entries, &query);
    let selected = center.selected.min(filtered.len().saturating_sub(1));
    let t = cx.theme();
    let dark = t.is_dark();
    let actions_for_key: Rc<Vec<CommandAction>> =
        Rc::new(filtered.iter().map(|e| e.action.clone()).collect());
    let total_rows = filtered.len();

    let mut list = v_flex()
        .id("cmd-center-list")
        .flex_1()
        .min_h_0()
        .max_h(px(360.))
        .overflow_y_scroll()
        .p_1p5()
        .gap(px(2.));

    if filtered.is_empty() {
        list = list.child(
            v_flex()
                .w_full()
                .py_8()
                .items_center()
                .gap_1p5()
                .child(
                    shell::icon("search")
                        .size(px(20.))
                        .text_color(t.muted_foreground.opacity(0.6)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("未找到匹配的工作区、仓库或命令"),
                ),
        );
    } else {
        let mut last_group = "";
        for (i, entry) in filtered.into_iter().enumerate() {
            if entry.group != last_group {
                last_group = entry.group;
                list = list.child(
                    div()
                        .px_2p5()
                        .pt(if i == 0 { px(4.) } else { px(8.) })
                        .pb(px(2.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted_foreground.opacity(0.85))
                        .child(entry.group),
                );
            }
            let is_sel = i == selected;
            let action = entry.action;
            list = list.child(
                h_flex()
                    .id(("cmd-entry", i))
                    .w_full()
                    .h(px(34.))
                    .px_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(is_sel, |el| {
                        el.bg(t.primary.opacity(if dark { 0.24 } else { 0.12 }))
                            .text_color(t.foreground)
                    })
                    .when(!is_sel, |el| el.hover(|s| s.bg(t.list_hover)))
                    .on_mouse_move(cx.listener(move |shell, _, _, cx| {
                        shell.hover_command_center_index(i, cx);
                    }))
                    .on_click(cx.listener(move |shell, _, w, cx| {
                        shell.execute_command_action(action.clone(), w, cx);
                    }))
                    .child(
                        shell::icon(entry.icon)
                            .size(px(15.))
                            .flex_shrink_0()
                            .text_color(if is_sel {
                                t.primary
                            } else {
                                t.muted_foreground
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_baseline()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_sm()
                                    .font_weight(if is_sel {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(entry.label),
                            )
                            .when(!entry.subtitle.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child(entry.subtitle),
                                )
                            }),
                    )
                    .when(!entry.shortcut.is_empty(), |row| {
                        row.child(shell::kbd_hint(entry.shortcut, "", cx))
                    }),
            );
        }
    }

    let card = v_flex()
        .id("cmd-center-card")
        .w(px(640.))
        .max_h(px(476.))
        .mt(px(72. - 12. * (1.0 - progress)))
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(if dark {
            rgba(0xffffff24).into()
        } else {
            t.border.opacity(0.95)
        })
        .bg(shell::glass_surface(cx))
        .shadow_lg()
        .opacity(progress)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .capture_key_down(cx.listener(move |shell, ev: &KeyDownEvent, w, cx| {
            match ev.keystroke.key.as_str() {
                "escape" => {
                    cx.stop_propagation();
                    shell.close_command_center(w, cx);
                }
                "up" => {
                    cx.stop_propagation();
                    if total_rows > 0 {
                        shell.step_command_center(-1, total_rows, cx);
                    }
                }
                "down" => {
                    cx.stop_propagation();
                    if total_rows > 0 {
                        shell.step_command_center(1, total_rows, cx);
                    }
                }
                "enter" => {
                    if let Some(action) = actions_for_key.get(selected).cloned() {
                        cx.stop_propagation();
                        shell.execute_command_action(action, w, cx);
                    }
                }
                _ => {}
            }
        }))
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(t.border.opacity(0.75))
                .child(
                    shell::icon("search")
                        .size(px(16.))
                        .flex_shrink_0()
                        .text_color(t.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&center.input).appearance(false).small()),
                )
                .child(shell::kbd_hint("Esc", "关闭", cx)),
        )
        .child(list)
        .child(
            h_flex()
                .w_full()
                .h(px(30.))
                .px_3()
                .gap_3()
                .items_center()
                .border_t_1()
                .border_color(t.border.opacity(0.6))
                .bg(t.muted.opacity(0.24))
                .text_size(px(11.))
                .text_color(t.muted_foreground)
                .child(shell::kbd_hint("↑↓", "选择", cx))
                .child(shell::kbd_hint("↵", "执行", cx))
                .child(div().flex_1())
                .child(div().child(format!("{total_rows} 条匹配"))),
        );

    div()
        .id("cmd-center-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .bg(black().opacity(0.26 * progress))
        .on_click(cx.listener(|shell, _, w, cx| {
            shell.close_command_center(w, cx);
        }))
        .child(card)
        .into_any_element()
}

impl WorkspacePreview {
    /// 构建顶部灵动状态胶囊使用的轻量只读状态快照。
    pub(super) fn island_snapshot(&self, cx: &App) -> IslandSnapshot {
        let workspace = self
            .workspace_root_path()
            .map(short_name)
            .unwrap_or_default();
        let context = if let Some(p) = &self.git {
            crate::repositories::head(&p.snapshot.head)
        } else if let Some(prof) = &self.session.profile {
            format!("{} 仓", prof.repositories.len())
        } else {
            String::new()
        };
        let (cicd_running, cicd_stage, cicd_done, cicd_total) = self
            .ops
            .as_ref()
            .map(|o| {
                let c = &o.cicd;
                if !c.running {
                    return (false, None, 0, 0);
                }
                let total = c.live_targets.len();
                let done = c
                    .live_targets
                    .iter()
                    .filter(|r| {
                        matches!(
                            r.stage,
                            TargetStage::Passed | TargetStage::Failed | TargetStage::Skipped
                        )
                    })
                    .count();
                let stage = c
                    .live_targets
                    .iter()
                    .find(|r| {
                        matches!(
                            r.stage,
                            TargetStage::Preflight
                                | TargetStage::Building
                                | TargetStage::Verifying
                                | TargetStage::Uploading
                                | TargetStage::Deploying
                        )
                    })
                    .map(|r| format!("{} · {}", r.stage.label(), r.label));
                (true, stage, done, total)
            })
            .unwrap_or((false, None, 0, 0));
        let active_task = self
            .tasks
            .write_label()
            .or_else(|| {
                self.tasks.loading_label_for(&[
                    Lane::GitRepo,
                    Lane::GitPageMore,
                    Lane::GitCommit,
                    Lane::GitDiff,
                    Lane::GitBlame,
                    Lane::GitSearch,
                    Lane::GitTree,
                    Lane::GitFile,
                    Lane::Work,
                    Lane::Documents,
                    Lane::Ops,
                    Lane::Mcp,
                    Lane::Policy,
                    Lane::Scan,
                ])
            })
            .map(ToOwned::to_owned);
        let _ = cx;
        IslandSnapshot {
            workspace,
            context,
            cicd_running,
            cicd_stage,
            cicd_done,
            cicd_total,
            active_task,
            bg_running: self.running_bg_count(),
            pending_approvals: self.pending_approvals_count(),
            has_error: self.error.is_some(),
        }
    }

    /// 供全局命令中心读取当前工作区的仓库列表、CI/CD 环境与 Git 快捷状态。
    pub(super) fn append_workspace_commands(&self, out: &mut Vec<CommandEntry>) {
        if let Some(prof) = &self.session.profile {
            for co in &prof.repositories {
                let name = self.repo_display_name(&co.relative_path);
                let rel = co.relative_path.display().to_string();
                let cwd = prof.workspace.root.path.join(&co.relative_path);
                out.push(CommandEntry {
                    group: "当前工作区仓库",
                    label: format!("Git · {name}"),
                    subtitle: rel.clone(),
                    icon: "folder-git-2",
                    shortcut: "",
                    keywords: format!("repo git {name} {rel}"),
                    action: CommandAction::OpenRepoGit(co.clone()),
                });
                out.push(CommandEntry {
                    group: "当前工作区仓库",
                    label: format!("命令 · {name}"),
                    subtitle: rel.clone(),
                    icon: "terminal",
                    shortcut: "",
                    keywords: format!("ops cmd command {name} {rel}"),
                    action: CommandAction::OpenRepoOps { rel, cwd },
                });
            }
        }
        if let Some(ops) = &self.ops {
            for (idx, env) in ops.cicd.config.environments.iter().enumerate() {
                out.push(CommandEntry {
                    group: "CI/CD 环境",
                    label: format!("CI/CD · {}", env.name),
                    subtitle: if env.production {
                        "正式环境".into()
                    } else {
                        "测试 / 预发环境".into()
                    },
                    icon: "rocket",
                    shortcut: "",
                    keywords: format!("cicd deploy pipeline {}", env.name),
                    action: CommandAction::OpenCicd(Some(idx)),
                });
            }
        }
    }

    /// 切换全局命令中心直达 CI/CD 指定环境。
    pub(super) fn open_cicd_env(
        &mut self,
        env_idx: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ops_cicd(window, cx);
        if let (Some(idx), Some(ops)) = (env_idx, &mut self.ops)
            && idx < ops.cicd.config.environments.len()
        {
            ops.cicd.active_env = idx;
            cx.notify();
        }
    }

    /// 弹出右侧「空间活动中心」原生抽屉（通过壳层事件避免 `Sheet` 裁切）。
    pub(super) fn open_activity_sheet(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(WorkspaceEvent::OpenRightDrawer(DrawerKind::Activity));
    }

    /// 构建右侧「空间活动中心」抽屉内容。
    pub(super) fn build_activity_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let snap = self.island_snapshot(cx);
        let latest_run = self.ops.as_ref().and_then(|o| o.cicd.runs.first().cloned());
        let open_shells = self.open_shell_count();
        let bg_items: Vec<(u64, String, String, bool, bool)> = self
            .bg_runs
            .iter()
            .map(|r| {
                (
                    r.id,
                    r.checkout_label.clone(),
                    r.title.clone(),
                    r.is_running(),
                    r.is_shell,
                )
            })
            .collect();
        let last_err = self.error.clone();
        let last_ok = self.receipt.clone();
        let owner = Some(owner);
        let t = cx.theme();
        let mut body = v_flex().w_full().gap_3();

        let o_cicd = owner.clone();
        let o_mcp = owner.clone();
        let o_err = owner.clone();
        let o_ok = owner.clone();

        let mut cicd_card =
            v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .rounded(px(10.))
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.18))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(shell::icon("rocket").size(px(14.)).text_color(
                            if snap.cicd_running {
                                t.primary
                            } else {
                                t.muted_foreground
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("CI/CD 流水线"),
                        )
                        .when_some(o_cicd, |row, o| {
                            row.child(
                                Button::new("drawer-open-cicd")
                                    .xsmall()
                                    .ghost()
                                    .label("打开")
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| v.open_ops_cicd(w, cx));
                                    }),
                            )
                        }),
                );
        if snap.cicd_running {
            cicd_card = cicd_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        ProgressCircle::new("drawer-cicd-prog")
                            .small()
                            .loading(true),
                    )
                    .child(div().text_xs().text_color(t.primary).child(format!(
                        "{} ({}/{})",
                        snap.cicd_stage.as_deref().unwrap_or("执行中"),
                        snap.cicd_done,
                        snap.cicd_total
                    ))),
            );
        } else if let Some(run) = &latest_run {
            cicd_card = cicd_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(shell::badge(
                        if run.passed {
                            "通过"
                        } else if run.cancelled {
                            "中止"
                        } else {
                            "失败"
                        },
                        if run.passed {
                            shell::Tone::Success
                        } else if run.cancelled {
                            shell::Tone::Warning
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.muted_foreground)
                            .child(format!(
                                "{} · {} · {}",
                                run.started_at,
                                run.env_name,
                                run.mode.label()
                            )),
                    ),
            );
        } else {
            cicd_card = cicd_card.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("暂无执行记录"),
            );
        }
        body = body.child(cicd_card);

        if snap.pending_approvals > 0 {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.06))
                    .child(shell::pulse_dot("drawer-mcp-dot", t.danger))
                    .child(div().flex_1().text_xs().text_color(t.danger).child(format!(
                        "有 {} 项 MCP 操作等待人工审批",
                        snap.pending_approvals
                    )))
                    .when_some(o_mcp, |row, o| {
                        row.child(
                            Button::new("drawer-open-mcp")
                                .xsmall()
                                .outline()
                                .label("去审批")
                                .on_click(move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| v.open_mcp_view(w, cx));
                                }),
                        )
                    }),
            );
        }

        let mut bg_card = v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.muted.opacity(0.18))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        shell::icon("terminal")
                            .size(px(14.))
                            .text_color(t.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "后台任务 ({}) · 交互终端 ({open_shells})",
                                snap.bg_running
                            )),
                    ),
            );
        if bg_items.is_empty() {
            bg_card = bg_card.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("当前没有后台运行的命令或终端会话。"),
            );
        } else {
            for (id, co_label, title, running, is_shell) in &bg_items {
                let bid = *id;
                let o_focus = owner.clone();
                let o_stop = owner.clone();
                let active_cmd = *running && !*is_shell;
                bg_card = bg_card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(if active_cmd {
                            shell::pulse_dot(("drawer-bg-dot", bid as usize), t.success)
                        } else if *is_shell && *running {
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(t.primary.opacity(0.65))
                                .into_any_element()
                        } else {
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(t.muted_foreground.opacity(0.4))
                                .into_any_element()
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(format!("{co_label} · {title}")),
                        )
                        .child(shell::badge(
                            if active_cmd {
                                "运行中"
                            } else if *is_shell && *running {
                                "就绪"
                            } else {
                                "已结束"
                            },
                            if active_cmd {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        ))
                        .when_some(o_focus, |row, o| {
                            row.child(
                                Button::new(("drawer-bg-open", bid as usize))
                                    .xsmall()
                                    .ghost()
                                    .label("查看")
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| v.focus_bg_run(bid, w, cx));
                                    }),
                            )
                        })
                        .when(active_cmd, |row| {
                            row.when_some(o_stop, |r, o| {
                                r.child(
                                    Button::new(("drawer-bg-stop", bid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("停止")
                                        .on_click(move |_, _, cx| {
                                            let _ = o
                                                .update(cx, |v, cx| v.stop_background_run(bid, cx));
                                        }),
                                )
                            })
                        }),
                );
            }
        }
        body = body.child(bg_card);

        if let Some(err) = &last_err {
            let err_detail = err.clone();
            body = body.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.06))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.danger)
                            .child("最近错误"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(18.))
                            .whitespace_normal()
                            .text_color(t.foreground)
                            .child(err.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .pt_1()
                            .child(
                                Button::new("drawer-err-detail")
                                    .xsmall()
                                    .outline()
                                    .label("查看详情")
                                    .on_click(move |_, w, cx| {
                                        Self::open_text_detail_dialog(
                                            "错误详情",
                                            err_detail.clone(),
                                            true,
                                            w,
                                            cx,
                                        );
                                    }),
                            )
                            .when_some(o_err, |r, o| {
                                r.child(
                                    Button::new("drawer-err-clear")
                                        .xsmall()
                                        .ghost()
                                        .label("清除")
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.error = None;
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    ),
            );
        } else if let Some(ok) = &last_ok {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.success.opacity(0.3))
                    .bg(t.success.opacity(0.06))
                    .child(
                        shell::icon("circle-check")
                            .size(px(14.))
                            .text_color(t.success),
                    )
                    .child(div().flex_1().min_w_0().text_xs().child(ok.clone()))
                    .when_some(o_ok, |r, o| {
                        r.child(
                            Button::new("drawer-ok-clear")
                                .xsmall()
                                .ghost()
                                .label("清除")
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.receipt = None;
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            );
        }

        ("空间活动中心".into(), 420.0, body.into_any_element())
    }

    /// 渲染「多仓空间总览」Bento 卡片墙视图（纯只读聚合既有会话与缓存状态，零同步 Git 开销）。
    pub(super) fn bento_overview_body(
        &self,
        _window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = cx.theme();
        let dark = t.is_dark();
        let Some(profile) = &self.session.profile else {
            return shell::panel(cx)
                .flex_1()
                .child(shell::toolbar(cx).child(shell::title("多仓空间总览")))
                .child(shell::empty(
                    "layout-grid",
                    "尚未选择工作区",
                    "请选择客户目录并完成仓库登记后，在此总览全部仓库状态。",
                    cx,
                ))
                .into_any_element();
        };

        let ws_name = short_name(&profile.workspace.root.path);
        let ws_path = profile.workspace.root.path.display().to_string();
        let repo_count = profile.repositories.len();
        let bg_running = self.running_bg_count();
        let approvals = self.pending_approvals_count();
        let recent_runs: Vec<_> = self
            .ops
            .as_ref()
            .map(|o| o.cicd.runs.iter().take(3).cloned().collect())
            .unwrap_or_default();
        let latest_run_tone = recent_runs.first().map(|r| {
            if r.passed {
                ("最近通过", shell::Tone::Success)
            } else if r.cancelled {
                ("最近中止", shell::Tone::Warning)
            } else {
                ("最近失败", shell::Tone::Danger)
            }
        });

        let header = shell::toolbar(cx)
            .child(
                shell::icon("layout-grid")
                    .size(px(15.))
                    .text_color(t.primary),
            )
            .child(shell::title(format!("{ws_name} · 空间总览")))
            .child(shell::badge(
                format!("{repo_count} 仓"),
                shell::Tone::Neutral,
                cx,
            ))
            .when(bg_running > 0, |bar| {
                bar.child(shell::badge(
                    format!("运行中 {bg_running}"),
                    shell::Tone::Success,
                    cx,
                ))
            })
            .when(approvals > 0, |bar| {
                bar.child(shell::badge(
                    format!("待审批 {approvals}"),
                    shell::Tone::Danger,
                    cx,
                ))
            })
            .when_some(latest_run_tone, |bar, (lbl, tone)| {
                bar.child(shell::badge(lbl, tone, cx))
            })
            .child(
                Button::new("bento-goto-cicd")
                    .small()
                    .outline()
                    .icon(shell::icon("rocket").size(px(12.)))
                    .label("CI/CD 流水线")
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
            )
            .child(
                Button::new("bento-refresh")
                    .small()
                    .ghost()
                    .icon(shell::icon("refresh-cw").size(px(12.)))
                    .tooltip("重新扫描工作区仓库   ⌘R")
                    .on_click(cx.listener(|v, _, w, cx| v.refresh(w, cx))),
            );

        let mut cards_grid = h_flex().w_full().flex_wrap().gap_3().items_start();
        for (idx, co) in profile.repositories.iter().enumerate() {
            let name = self.repo_display_name(&co.relative_path);
            let rel = co.relative_path.display().to_string();
            let cwd = profile.workspace.root.path.join(&co.relative_path);
            let proj_repo = self.runtime.projection().repos.get(&rel);
            let active_git = self
                .git
                .as_ref()
                .filter(|g| g.snapshot.checkout == *co)
                .map(|g| {
                    (
                        crate::repositories::head(&g.snapshot.head),
                        g.snapshot.status.changes.len(),
                    )
                })
                .or_else(|| proj_repo.map(|p| (p.branch.clone(), p.dirty_count)));
            let branch_label = active_git
                .as_ref()
                .map(|(br, _)| br.clone())
                .or_else(|| {
                    self.ops.as_ref().and_then(|o| {
                        o.cicd
                            .choices
                            .get(&rel)
                            .and_then(|c| c.checkouts.iter().find(|x| x.is_primary))
                            .map(|x| x.branch.clone())
                    })
                })
                .unwrap_or_else(|| "点击进入 Git".into());
            let dirty_count = active_git.map(|(_, n)| n).unwrap_or(0);
            let wt_count = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.choices.get(&rel).map(|c| c.checkouts.len()))
                .unwrap_or(1);
            let extra_wt_branches: Vec<String> = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.choices.get(&rel))
                .map(|c| {
                    c.checkouts
                        .iter()
                        .filter(|x| !x.is_primary)
                        .map(|x| x.branch.clone())
                        .collect()
                })
                .unwrap_or_default();
            let cmd_count = self
                .ops
                .as_ref()
                .and_then(|o| o.repo_ops.repos.iter().find(|r| r.rel == rel))
                .map(|r| r.commands.len())
                .unwrap_or(0);
            let cicd_live = self.ops.as_ref().and_then(|o| {
                o.cicd
                    .live_targets
                    .iter()
                    .find(|r| r.repo_rel == rel)
                    .cloned()
            });
            let latest_commit: Option<(String, String)> = self
                .git
                .as_ref()
                .filter(|g| g.snapshot.checkout == *co)
                .and_then(|g| {
                    g.snapshot.commits.first().map(|c| {
                        let oid = c.oid.short().to_owned();
                        (oid, c.subject.clone())
                    })
                })
                .or_else(|| {
                    cicd_live
                        .as_ref()
                        .filter(|c| !c.commit_oid.is_empty())
                        .map(|c| {
                            let short = if c.commit_oid.len() >= 8 {
                                c.commit_oid[..8].to_owned()
                            } else {
                                c.commit_oid.clone()
                            };
                            (short, c.branch.clone())
                        })
                });
            let cicd_error = cicd_live
                .as_ref()
                .filter(|c| c.stage == gitspace_workspace::TargetStage::Failed)
                .and_then(|c| c.error.clone());
            let bg_live = self.running_bg_for_checkout(co).is_some();

            let co_open = co.clone();
            let co_git = co.clone();
            let co_term = co.clone();
            let rel_ops = rel.clone();
            let cwd_ops = cwd.clone();
            let cwd_term = cwd;
            let rel_tip = rel.clone();

            let card_inner = v_flex()
                .id(("bento-card", idx))
                .flex_grow(1.0)
                .flex_basis(px(290.))
                .min_w(px(260.))
                .max_w(px(460.))
                .p_3()
                .gap_2p5()
                .rounded(px(12.))
                .border_1()
                .border_color(if dark {
                    rgba(0xffffff16).into()
                } else {
                    t.border.opacity(0.88)
                })
                .bg(t.background)
                .shadow_xs()
                .cursor_pointer()
                .hover(|s| s.border_color(t.primary.opacity(0.55)))
                .on_click(cx.listener(move |v, _, w, cx| {
                    let q = v.query_for_checkout(co_open.clone());
                    v.open_git(q, w, cx);
                }))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(
                            shell::icon("folder-git-2")
                                .size(px(16.))
                                .flex_shrink_0()
                                .text_color(t.primary),
                        )
                        .child(
                            div()
                                .id(("bento-name", idx))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .tooltip(move |w, cx| Tooltip::new(rel_tip.clone()).build(w, cx))
                                .child(name),
                        )
                        .when(bg_live, |row| {
                            row.child(shell::pulse_dot(("bento-bg-dot", idx), t.success))
                        })
                        .when_some(cicd_live.as_ref(), |row, rec| {
                            row.child(shell::badge(
                                rec.stage.label(),
                                super::ops::cicd::stage_tone(rec.stage),
                                cx,
                            ))
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_center()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child(shell::icon("git-branch").size(px(12.)).flex_shrink_0())
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font_family.clone())
                                .child(branch_label),
                        )
                        .when(dirty_count > 0, |r| {
                            r.child(shell::badge(
                                format!("{dirty_count} 变更"),
                                shell::Tone::Warning,
                                cx,
                            ))
                        })
                        .when(wt_count > 1, |r| {
                            r.child(shell::badge(
                                format!("{wt_count} 树"),
                                shell::Tone::Neutral,
                                cx,
                            ))
                        })
                        .when_some(
                            cicd_live.as_ref().and_then(|c| c.artifact_bytes),
                            |r, sz| {
                                r.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(t.mono_font_family.clone())
                                        .child(format_bytes(sz)),
                                )
                            },
                        )
                        .when(cmd_count > 0, |r| {
                            r.child(shell::badge(
                                format!("{cmd_count} 命令"),
                                shell::Tone::Neutral,
                                cx,
                            ))
                        }),
                )
                .when_some(latest_commit, |card, (sha, subj)| {
                    card.child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .text_size(px(11.))
                            .text_color(t.muted_foreground)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.primary.opacity(0.9))
                                    .child(sha),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(subj)),
                    )
                })
                .when(!extra_wt_branches.is_empty(), |card| {
                    let overflow = extra_wt_branches.len().saturating_sub(2);
                    card.child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .flex_wrap()
                            .items_center()
                            .children(extra_wt_branches.into_iter().take(2).map(|br| {
                                div()
                                    .max_w(px(160.))
                                    .truncate()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(t.muted.opacity(0.5))
                                    .text_size(px(10.5))
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.muted_foreground)
                                    .child(br)
                            }))
                            .when(overflow > 0, |r| {
                                r.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(t.muted_foreground)
                                        .child(format!("+{overflow}")),
                                )
                            }),
                    )
                })
                .when_some(cicd_error, |card, err| {
                    card.child(
                        div()
                            .w_full()
                            .truncate()
                            .px_2()
                            .py_1()
                            .rounded(px(5.))
                            .bg(t.danger.opacity(0.08))
                            .text_size(px(11.))
                            .text_color(t.danger)
                            .child(err),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .pt_1()
                        .gap_1p5()
                        .items_center()
                        .border_t_1()
                        .border_color(t.border.opacity(0.5))
                        .child(
                            Button::new(("bento-git", idx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("git-branch").size(px(11.)))
                                .label("Git")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    cx.stop_propagation();
                                    let q = v.query_for_checkout(co_git.clone());
                                    v.open_git(q, w, cx);
                                })),
                        )
                        .child(
                            Button::new(("bento-ops", idx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("play").size(px(11.)))
                                .label("命令")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    cx.stop_propagation();
                                    v.open_ops_for_checkout(
                                        rel_ops.clone(),
                                        cwd_ops.clone(),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("bento-term", idx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("terminal").size(px(11.)))
                                .label("终端")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    cx.stop_propagation();
                                    let id = v.start_terminal_session(
                                        co_term.clone(),
                                        cwd_term.clone(),
                                        w,
                                        cx,
                                    );
                                    v.focus_bg_run(id, w, cx);
                                })),
                        ),
                );
            cards_grid = cards_grid.child(shell::stagger_enter(
                ("bento-repo-stagger", idx),
                idx,
                repo_count,
                v_flex()
                    .flex_grow(1.0)
                    .flex_basis(px(290.))
                    .child(card_inner),
            ));
        }

        // 底部双摘要卡：最近 CI/CD + 工作区动态
        let mut cicd_summary = v_flex()
            .flex_1()
            .min_w(px(280.))
            .p_3p5()
            .gap_2()
            .rounded(px(12.))
            .border_1()
            .border_color(if dark {
                rgba(0xffffff16).into()
            } else {
                t.border.opacity(0.88)
            })
            .bg(t.muted.opacity(0.16))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(shell::icon("rocket").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("近期 CI/CD 流水线"),
                    )
                    .child(
                        Button::new("bento-cicd-all")
                            .xsmall()
                            .ghost()
                            .label("前往 →")
                            .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
                    ),
            );
        if recent_runs.is_empty() {
            cicd_summary = cicd_summary.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("尚未运行过本地 CI/CD 流水线，点击右上角即可打开。"),
            );
        } else {
            for (ridx, rec) in recent_runs.iter().enumerate() {
                cicd_summary = cicd_summary.child(
                    h_flex()
                        .id(("bento-run", ridx))
                        .w_full()
                        .gap_2()
                        .items_center()
                        .text_xs()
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
                        .child(div().flex_1().min_w_0().truncate().child(format!(
                            "{} · {} · {} ({} 仓)",
                            rec.started_at,
                            rec.env_name,
                            rec.mode.label(),
                            rec.targets.len()
                        ))),
                );
            }
        }

        let desk_counts = self.desk.as_ref().map(super::documents::Desk::doc_counts);
        let work_count = desk_counts
            .map(|(_, req, _)| req)
            .or_else(|| {
                self.board.as_ref().map(|b| {
                    b.pages()
                        .filter(|pg| {
                            pg.document.kind == gitspace_domain::documents::Kind::Requirement
                        })
                        .count()
                })
            })
            .unwrap_or_else(|| self.runtime.projection().docs.req_count);
        let activity_summary = v_flex()
            .flex_1()
            .min_w(px(280.))
            .p_3p5()
            .gap_2()
            .rounded(px(12.))
            .border_1()
            .border_color(if dark {
                rgba(0xffffff16).into()
            } else {
                t.border.opacity(0.88)
            })
            .bg(t.muted.opacity(0.16))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(shell::icon("activity").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("工作区实时动态"),
                    )
                    .child(
                        Button::new("bento-open-sheet")
                            .xsmall()
                            .ghost()
                            .label("活动中心 →")
                            .on_click(cx.listener(|v, _, w, cx| v.open_activity_sheet(w, cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(shell::badge(
                        format!("需求 {work_count}"),
                        shell::Tone::Neutral,
                        cx,
                    ))
                    .child(shell::badge(
                        format!("后台会话 {}", self.bg_runs.len()),
                        if bg_running > 0 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Neutral
                        },
                        cx,
                    ))
                    .child(shell::badge(
                        format!("MCP 待审批 {approvals}"),
                        if approvals > 0 {
                            shell::Tone::Danger
                        } else {
                            shell::Tone::Neutral
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .font_family(t.mono_font_family.clone())
                    .text_color(t.muted_foreground)
                    .truncate()
                    .child(ws_path),
            );

        let recent_docs: Vec<(String, String, String)> = self
            .desk
            .as_ref()
            .map(super::documents::Desk::recent_pages)
            .filter(|v| !v.is_empty())
            .or_else(|| {
                self.board.as_ref().map(|b| {
                    b.pages()
                        .take(5)
                        .map(|pg| {
                            let st = pg.document.state.clone().unwrap_or_else(|| "doc".into());
                            (pg.document.key.id.clone(), pg.document.title.clone(), st)
                        })
                        .collect()
                })
            })
            .unwrap_or_default();
        let active_req_count = desk_counts
            .map(|(_, _, active)| active)
            .or_else(|| {
                self.board.as_ref().map(|b| {
                    b.pages()
                        .filter(|pg| {
                            pg.document.kind == gitspace_domain::documents::Kind::Requirement
                                && matches!(
                                    pg.document.state.as_deref(),
                                    Some("active" | "review" | "in_progress")
                                )
                        })
                        .count()
                })
            })
            .unwrap_or(0);
        let mut docs_summary = v_flex()
            .flex_1()
            .min_w(px(280.))
            .p_3p5()
            .gap_2()
            .rounded(px(12.))
            .border_1()
            .border_color(if dark {
                rgba(0xffffff16).into()
            } else {
                t.border.opacity(0.88)
            })
            .bg(t.muted.opacity(0.16))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(shell::icon("book-open").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("文档与需求动态"),
                    )
                    .when(active_req_count > 0, |r| {
                        r.child(shell::badge(
                            format!("进行中 {active_req_count}"),
                            shell::Tone::Primary,
                            cx,
                        ))
                    })
                    .child(
                        Button::new("bento-goto-docs")
                            .xsmall()
                            .ghost()
                            .label("文档库 →")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Documents.index(), w, cx)
                            })),
                    ),
            );
        if recent_docs.is_empty() {
            docs_summary = docs_summary.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(t.muted_foreground)
                            .child("尚未加载本区文档与需求动态。"),
                    )
                    .child(
                        Button::new("bento-load-docs")
                            .xsmall()
                            .outline()
                            .label("载入文档")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.read_work(false, w, cx);
                                v.open_documents(w, cx);
                            })),
                    ),
            );
        } else {
            for (didx, (did, title, state)) in recent_docs.iter().enumerate() {
                let doc_id = did.clone();
                docs_summary = docs_summary.child(
                    h_flex()
                        .id(("bento-doc", didx))
                        .w_full()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .cursor_pointer()
                        .rounded(px(5.))
                        .px_1()
                        .py(px(2.))
                        .hover(|s| s.bg(t.list_hover))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.pending_doc_id = Some(doc_id.clone());
                            v.navigate_view(PrimaryView::Documents.index(), w, cx);
                        }))
                        .child(shell::badge(
                            state.clone(),
                            if state == "done" {
                                shell::Tone::Success
                            } else if state == "review" {
                                shell::Tone::Warning
                            } else {
                                shell::Tone::Primary
                            },
                            cx,
                        ))
                        .child(div().flex_1().min_w_0().truncate().child(title.clone())),
                );
            }
        }

        shell::panel(cx)
            .flex_1()
            .child(header)
            .child(
                v_flex()
                    .id("bento-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_4()
                    .child(cards_grid)
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_3()
                            .items_stretch()
                            .child(docs_summary)
                            .child(cicd_summary)
                            .child(activity_summary),
                    ),
            )
            .into_any_element()
    }
}
