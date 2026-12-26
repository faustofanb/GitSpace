//! CI/CD 流水线主工作台路由面板：
//! 单行顶部工具栏（本地/远端 | 流水线切换 | 环境切换 | 编排/战情/配置 | 预演/构建/发布），
//! 严格分离「编排（DAG 画布 + 节点配置，无日志）」「战情（实时态势 + 日志）」「配置（4 分类统一中心）」。

use super::*;

impl WorkspacePreview {
    /// 渲染「CI/CD」一级子视图。
    pub(in crate::preview::ops) fn cicd_body(
        &self,
        ops: &Ops,
        top_bar: Div,
        filter: Option<Stateful<Div>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &ops.cicd;
        let owner_tab = cx.weak_entity();
        let tab_bar = shell::segmented_bar(
            "cicd-tab-seg",
            &["本地流水线", "远端流水线"],
            usize::from(state.tab == CicdTab::Remote),
            move |ix, _, cx| {
                let tab = if ix == 0 {
                    CicdTab::Local
                } else {
                    CicdTab::Remote
                };
                let _ = owner_tab.update(cx, |v, cx| {
                    if let Some(o) = &mut v.ops
                        && o.cicd.tab != tab
                    {
                        o.cicd.tab = tab;
                        cx.notify();
                    }
                });
            },
        );
        if state.tab == CicdTab::Remote {
            let mut main = shell::pane(cx)
                .child(top_bar)
                .child(shell::toolbar(cx).child(tab_bar).child(div().flex_1()));
            if let Some(filter) = filter {
                main = main.child(filter);
            }
            return self.pipeline_body(ops, main, cx);
        }

        let busy = state.running;
        let env_v2 = state.current_env_v2();
        let is_prod = env_v2.is_some_and(|e| e.production);

        // 流水线切换下拉菜单
        let active_pipe_name = state
            .active_pipeline()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "默认流水线".into());
        let pipe_list: Vec<(String, String)> = state
            .config_v2
            .pipelines
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let active_pipe_id = state.active_pipeline().map(|p| p.id.clone());
        let owner_pipe = cx.weak_entity();
        let pipe_selector = Button::new("cicd-pipe-selector")
            .xsmall()
            .outline()
            .disabled(busy)
            .icon(shell::icon("layers").size(px(12.)))
            .label(truncate_chars(&active_pipe_name, 18))
            .tooltip("切换或新建 DAG 流水线")
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.label("选择流水线");
                for (pid, pname) in &pipe_list {
                    let is_cur = active_pipe_id.as_deref() == Some(pid.as_str());
                    let o = owner_pipe.clone();
                    let pid_c = pid.clone();
                    menu = menu.item(
                        PopupMenuItem::new(if is_cur {
                            format!("✓ {pname}")
                        } else {
                            pname.clone()
                        })
                        .icon(shell::menu_icon("layers"))
                        .on_click(move |_, _, cx| {
                            let _ = o.update(cx, |v, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.config_v2.active_pipeline_id = Some(pid_c.clone());
                                    o.cicd.selected_job_id = o
                                        .cicd
                                        .active_pipeline()
                                        .and_then(|p| p.jobs.first())
                                        .map(|j| j.id.clone());
                                    o.cicd.selected_edge = None;
                                    o.cicd.studio_pan = (0.0, 0.0);
                                    o.cicd.sync_v1_projection();
                                    cx.notify();
                                }
                            });
                        }),
                    );
                }
                let o_new = owner_pipe.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("+ 新建流水线…")
                            .icon(shell::menu_icon("plus"))
                            .on_click(move |_, w, cx| {
                                let _ = o_new.update(cx, |v, cx| {
                                    v.open_create_pipeline_dialog(w, cx);
                                });
                            }),
                    )
                    .scrollable(true)
                    .max_h(px(360.))
            });

        // 环境切换胶囊
        let env_pills = shell::segmented_wrap(cx).children(
            state
                .config_v2
                .environments
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    let active = i == state.active_env;
                    let prod = e.production;
                    shell::segmented_item(
                        SharedString::from(format!("cicd-env-{}", e.id)),
                        active,
                        cx,
                    )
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
                                o.cicd.config_env_idx = i;
                                cx.notify();
                            }
                        }))
                    })
                }),
        );

        // 三态主导航：[编排 | 战情 | 配置]
        let view_modes = [
            CicdViewMode::Studio,
            CicdViewMode::WarRoom,
            CicdViewMode::Config,
        ];
        let view_idx = view_modes
            .iter()
            .position(|&m| m == state.view_mode)
            .unwrap_or(0);
        let owner_mode = cx.weak_entity();
        let view_switch = shell::SegmentedControl::new("cicd-mode-seg", view_idx)
            .option_full(
                Some("layout-grid"),
                "编排",
                Some(SharedString::from(
                    "可视化 DAG 编排画布与节点配置（无日志）",
                )),
            )
            .option_full(
                Some("activity"),
                "战情",
                Some(SharedString::from(
                    "实时 DAG 波次态势、步骤时间轴与流式日志（⌘B）",
                )),
            )
            .option_full(
                Some("settings"),
                "配置",
                Some(SharedString::from(
                    "统一管理环境与多协议连接、执行器、工具链与脚本",
                )),
            )
            .on_select(move |ix, _, cx| {
                let Some(&mode) = view_modes.get(ix) else {
                    return;
                };
                let _ = owner_mode.update(cx, |v, cx| {
                    if let Some(o) = &mut v.ops
                        && o.cicd.view_mode != mode
                    {
                        o.cicd.view_mode = mode;
                        if mode == CicdViewMode::Config {
                            o.cicd.config_env_idx = o.cicd.active_env;
                        }
                        cx.notify();
                    }
                });
            });

        let toolbar_left = h_flex()
            .id("cicd-toolbar-left")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_2()
            .items_center()
            .child(div().flex_shrink_0().child(tab_bar))
            .child(shell::divider_v(cx))
            .child(div().flex_shrink_0().child(pipe_selector))
            .child(shell::divider_v(cx))
            .child(div().flex_shrink_0().child(env_pills))
            .child(shell::divider_v(cx))
            .child(div().flex_shrink_0().child(view_switch));

        let mut right_actions = h_flex().flex_shrink_0().gap_1p5().items_center();
        if state.unsaved && !busy {
            right_actions = right_actions
                .child(
                    Button::new("retry-config-save")
                        .small()
                        .primary()
                        .label("重试保存草稿")
                        .on_click(
                            cx.listener(|v, _, _, cx| v.persist_cicd_config_v2("已保存草稿", cx)),
                        ),
                )
                .child(
                    Button::new("reload-config-draft")
                        .small()
                        .outline()
                        .label("重读正式配置")
                        .on_click(cx.listener(|v, _, w, cx| v.confirm_discard_cicd_draft(w, cx))),
                );
        } else if busy {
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
            right_actions = right_actions
                .child(
                    Button::new("cicd-dry-run")
                        .small()
                        .outline()
                        .label("预演")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run_v2(CicdRunMode::DryRun, None, None, w, cx);
                        })),
                )
                .child(
                    Button::new("cicd-build-only")
                        .small()
                        .outline()
                        .icon(shell::icon("package").size(px(12.)))
                        .label("仅构建")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run_v2(CicdRunMode::BuildOnly, None, None, w, cx);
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
                            "跳过构建，校验既有产物并执行发布步骤"
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run_v2(CicdRunMode::DeployOnly, None, None, w, cx);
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
                            "按 DAG 拓扑执行完整构建、校验与多协议发布流程"
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run_v2(CicdRunMode::BuildAndDeploy, None, None, w, cx);
                        })),
                );
        }

        let action_bar = shell::toolbar(cx)
            .gap_2()
            .overflow_hidden()
            .child(toolbar_left)
            .child(right_actions);

        let content: AnyElement = match state.view_mode {
            CicdViewMode::Studio => self.render_cicd_studio(ops, window, cx),
            CicdViewMode::WarRoom => self.render_cicd_war_room(ops, window, cx),
            CicdViewMode::Config => self.render_cicd_config_center(ops, window, cx),
        };

        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(top_bar)
            .child(action_bar)
            .child(content)
            .into_any_element()
    }
}
