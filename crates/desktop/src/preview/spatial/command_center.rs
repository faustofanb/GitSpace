//! 工作区命令中心面板状态、检索过滤与浮层渲染。

use super::*;

/// 悬浮命令中心可执行动作类型。
#[derive(Clone, Debug)]
pub(in crate::preview) enum CommandAction {
    /// 切换或加载已登记工作区。
    SwitchWorkspace(WorkspaceKey),
    /// 弹出选择目录以登记新工作区。
    ChooseWorkspaceDir,
    /// 重新扫描全局工作区登记表。
    ReloadCatalog,
    /// 切换当前工作区一级视图。
    OpenView(PrimaryView),
    /// 直达指定需求详情。
    OpenRequirement(String),
    /// 新建需求草稿。
    NewRequirement,
    /// 打开需求视图并切至待分诊筛选。
    OpenWorkTriage,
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
    OpenAppearanceSettings,
    /// 收起或展开当前视图主侧栏。
    ToggleSidebar,
    /// 打开右侧空间活动中心抽屉。
    OpenActivitySheet,
}

/// 命令中心单条检索条目。
#[derive(Clone, Debug)]
pub(in crate::preview) struct CommandEntry {
    /// 分组标题。
    pub(in crate::preview) group: &'static str,
    /// 主标题。
    pub(in crate::preview) label: String,
    /// 辅助路径或说明。
    pub(in crate::preview) subtitle: String,
    /// 1.5px 线性 SVG 图标名。
    pub(in crate::preview) icon: &'static str,
    /// 快捷键提示文本。
    pub(in crate::preview) shortcut: &'static str,
    /// 用于模糊匹配的小写检索关键字。
    pub(in crate::preview) keywords: String,
    /// 确认后执行的动作。
    pub(in crate::preview) action: CommandAction,
}

/// 驻留在窗口壳层 `AppShell` 上的 Raycast 风格悬浮命令中心状态。
pub(in crate::preview) struct CommandCenter {
    /// 顶部搜索框输入状态。
    pub(in crate::preview) input: Entity<InputState>,
    /// 当前高亮候选下标。
    pub(in crate::preview) selected: usize,
    /// 是否以「工作区切换」优先排序（`⌘T` 模式）。
    pub(in crate::preview) workspace_first: bool,
    /// 列表滚动句柄（用于键盘上下导航自动滚入视口）。
    pub(in crate::preview) scroll: ScrollHandle,
    /// 监听输入变更以自动将高亮重置到首项。
    _sub: Subscription,
}

impl CommandCenter {
    /// 创建命令中心状态并立即订阅输入变更。
    pub(in crate::preview) fn new(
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
            scroll: ScrollHandle::new(),
            _sub,
        }
    }

    /// 聚焦命令中心搜索输入框。
    pub(in crate::preview) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }
}

/// 根据当前查询文本过滤并截断命令条目，保持高亮与键盘直达流畅。
fn filter_commands(entries: Vec<CommandEntry>, query: &str) -> Vec<CommandEntry> {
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

/// 渲染悬浮在窗口顶部的 Raycast 风格命令中心（`⌘K` / `⌘T` 0ms 瞬时响应）。
pub(in crate::preview) fn render_command_center_overlay(
    center: &CommandCenter,
    entries: Vec<CommandEntry>,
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
        .overflow_x_hidden()
        .track_scroll(&center.scroll)
        .p_1p5()
        .gap(px(2.));
    let mut child_indices: Vec<usize> = Vec::with_capacity(total_rows);
    let mut cur_child = 0usize;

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
                cur_child += 1;
                list = list.child(
                    div()
                        .flex_shrink_0()
                        .px_2p5()
                        .pt(if i == 0 { px(4.) } else { px(8.) })
                        .pb(px(2.))
                        .text_size(crate::themes::type_scale(cx).caption)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted_foreground.opacity(0.85))
                        .child(entry.group),
                );
            }
            child_indices.push(cur_child);
            cur_child += 1;
            let is_sel = i == selected;
            let entry_id = SharedString::from(format!(
                "cmd-{}-{}-{}",
                entry.group, entry.label, entry.subtitle
            ));
            let action = entry.action;
            list = list.child(
                h_flex()
                    .id(entry_id)
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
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
                    .when(!is_sel, |el| {
                        el.hover(|s| s.bg(t.list_hover))
                            .active(|s| s.bg(t.secondary_active))
                    })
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
                                    .max_w(px(320.))
                                    .truncate()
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

    let child_indices = Rc::new(child_indices);
    let card = v_flex()
        .id("cmd-center-card")
        .w(px(640.))
        .max_w(relative(0.92))
        .max_h(px(476.))
        .mt(px(64.))
        .overflow_hidden()
        .rounded(t.radius_lg)
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::surface_bg(cx))
        .shadow_lg()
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
                        let next = (selected as isize - 1).rem_euclid(total_rows as isize) as usize;
                        let target_child = child_indices.get(next).copied().unwrap_or(next);
                        shell.step_command_center(-1, total_rows, target_child, cx);
                    }
                }
                "down" => {
                    cx.stop_propagation();
                    if total_rows > 0 {
                        let next = (selected as isize + 1).rem_euclid(total_rows as isize) as usize;
                        let target_child = child_indices.get(next).copied().unwrap_or(next);
                        shell.step_command_center(1, total_rows, target_child, cx);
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
                .text_size(crate::themes::type_scale(cx).caption)
                .text_color(t.muted_foreground)
                .child(shell::kbd_hint("↑↓", "选择", cx))
                .child(shell::kbd_hint("↵", "执行", cx))
                .child(div().flex_1())
                .child(
                    div()
                        .font_family(t.mono_font_family.clone())
                        .font_features(shell::tabular_figures())
                        .child(format!("{total_rows} 条匹配")),
                ),
        );

    div()
        .id("cmd-center-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .bg(crate::themes::drop_shadow_ink(cx).opacity(0.24))
        .on_click(cx.listener(|shell, _, w, cx| {
            shell.close_command_center(w, cx);
        }))
        .child(card)
        .into_any_element()
}
