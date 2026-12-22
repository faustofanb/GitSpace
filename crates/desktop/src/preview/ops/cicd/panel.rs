//! CI/CD 本地流水线主工作台画布（编排态 ↔ 战情态双态视图与目标矩阵）。

use super::*;

impl WorkspacePreview {
    /// 渲染「CI/CD」一级子视图（支持「编排态 ↔ 战情态」双态画布、5 阶段流光步进轨与侧滑抽屉）。
    pub(in crate::preview::ops) fn cicd_body(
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

            let active_log_repo = state.log_view.read(cx).active_repo_id();
            let target_log_active = active_log_repo == Some(t.id.as_str());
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
                                    let lv = o.cicd.log_view.clone();
                                    lv.update(cx, |lv, cx| {
                                        lv.open_repo_log_tab(&tid, fail_stage, cx);
                                    });
                                }
                            }))
                    })
                    .tooltip(move |w, cx| Tooltip::new(err_tip.clone()).build(w, cx))
                    .child(shell::icon("circle-alert").size(px(12.)).flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(err_text.replace('\n', " ")),
                    )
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
                            let lv = o.cicd.log_view.clone();
                            if let Some(ref tid) = war_jump_id {
                                lv.update(cx, |lv, cx| lv.open_repo_log_tab(tid, None, cx));
                            } else {
                                lv.update(cx, |lv, cx| lv.focus_summary(cx));
                            }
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

        let log_maximized = state.log_view.read(cx).is_maximized();
        let active_log_repo_owned = state.log_view.read(cx).active_repo_id().map(str::to_owned);
        let default_sum_h = if state.war_room { 152.0 } else { 196.0 };
        let summary_h = state
            .summary_height
            .unwrap_or(default_sum_h)
            .clamp(64.0, 520.0);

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
                                    let lv = o.cicd.log_view.clone();
                                    lv.update(cx, |lv, cx| {
                                        lv.open_repo_log_tab(&fail_id, Some(fail_stage), cx);
                                    });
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
                    let card_active = active_log_repo_owned.as_deref() == Some(rec.id.as_str());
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
                                        let lv = o.cicd.log_view.clone();
                                        lv.update(cx, |lv, cx| {
                                            lv.open_repo_log_tab(&jid, None, cx);
                                        });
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
                                            let lv = o.cicd.log_view.clone();
                                            lv.update(cx, |lv, cx| {
                                                lv.open_repo_log_tab(&tid, Some(stage), cx);
                                            });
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

        let log_section = div()
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(state.log_view.clone());
        let dragging_vsplit = state.dragging_log_split.is_some();
        let right_pane = if let Some(sum_el) = summary_panel
            && !log_maximized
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
