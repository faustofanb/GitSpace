use super::*;
use gitcomet_ui_kit::icons::svg_icon;
use gitcomet_ui_kit::tooltip::GitCometTooltipExt as _;

impl AiWorkspaceView {
    pub(super) fn render_workflow_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let settings = self.state_entity.read(cx).settings.clone();
        let has_legacy = self.wf_requirements.iter().any(|r| r.source == "praxis_legacy");

        // Left pane: requirement list
        let mut filter_bar = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for &(code, label) in &[
            ("with_worktrees", "有工作树"),
            ("in_progress", "开发中"),
            ("verifying", "验收中"),
            ("completed", "已完成"),
            ("all", "全部"),
        ] {
            let active = self.wf_status_filter == code;
            let code_s = code.to_string();
            filter_bar = filter_bar.child(design::compact_action(
                format!("wf_flt_{code}"),
                None,
                label,
                false,
                active,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.wf_status_filter = code_s.clone();
                    this.reload_workflow_async(cx);
                },
            ));
        }

        let mut req_list = div()
            .id("wf_req_list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if self.wf_requirements.is_empty() {
            req_list = req_list.child(
                div()
                    .p_4()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child(if self.wf_status_filter == "with_worktrees" {
                        "当前没有匹配工作树的活跃需求（可切换到「全部」查看历史已完成需求，或点击「+ 新建需求」）。"
                    } else {
                        "暂无匹配需求，点击上方「+ 新建需求」开始创建跨仓任务。"
                    }),
            );
        } else {
            let ws_id_list = ws.config.id.clone();
            for req in &self.wf_requirements {
                let selected = self.wf_selected_req_id.as_deref() == Some(req.req_id.as_str());
                let rid = req.req_id.clone();
                let ws_id_click = ws_id_list.clone();
                let status_colors = match req.status.as_str() {
                    "in_progress" => theme.colors.status.warning,
                    "verifying" => theme.colors.status.info,
                    "implemented" => theme.colors.status.info,
                    "completed" => theme.colors.status.success,
                    "cancelled" => theme.colors.status.danger,
                    _ => theme.colors.status.info,
                };
                let src_label = match req.source.as_str() {
                    "praxis_legacy" => "外部账本",
                    "worktree_scan" => "工作树",
                    _ => "本地",
                };
                let wt_summary = if req.live_worktree_count == 0 {
                    format!("无工作树 · {src_label}")
                } else if req.ahead_commits > 0 {
                    format!(
                        "{} 个工作树 · ↑{} 提交 · {src_label}",
                        req.live_worktree_count, req.ahead_commits
                    )
                } else {
                    format!("{} 个工作树 · {src_label}", req.live_worktree_count)
                };

                req_list = req_list.child(
                    div()
                        .id(SharedString::from(format!("wf_row_{}", req.req_id)))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(if selected {
                            theme.colors.accent.foreground.opacity(0.45)
                        } else {
                            theme.colors.surface.canvas.opacity(0.0)
                        })
                        .bg(if selected {
                            theme.colors.accent.subtle_background
                        } else {
                            theme.colors.surface.canvas.opacity(0.0)
                        })
                        .hover_style(move |s| s.bg(theme.hover_overlay()))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.wf_selected_req_id = Some(rid.clone());
                            this.wf_show_create_form = false;
                            this.wf_preview = None;
                            this.wf_cmd_target_repo = None;
                            this.wf_selected_doc = None;
                            this.wf_selected_doc_preview = None;
                            this.state_entity.update(cx, |s, cx| {
                                s.selected_req.insert(ws_id_click.clone(), rid.clone());
                                cx.notify();
                            });
                            this.reload_selected_req_docs_async(cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.colors.foreground.emphasis)
                                        .child(req.req_id.clone()),
                                )
                                .child(design::semantic_pill(
                                    req.status_label_zh.clone(),
                                    status_colors,
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .text_size(theme.ui_text(12.5))
                                .text_color(theme.colors.foreground.primary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(req.short_name.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(theme.ui_text(10.5))
                                .text_color(theme.colors.foreground.secondary)
                                .child(wt_summary)
                                .child(
                                    req.updated_at
                                        .get(..10)
                                        .unwrap_or(req.updated_at.as_str())
                                        .to_string(),
                                ),
                        ),
                );
            }
        }

        let wf_list_w = self.state_entity.read(cx).settings.layout.workflow_list_width;
        let wf_list_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .workflow_list_collapsed;

        let mut left_pane = div()
            .w(px(wf_list_w))
            .flex_shrink_0()
            .h_full()
            .bg(theme.colors.surface.canvas)
            .flex()
            .flex_col()
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!("需求列表 ({})", self.wf_requirements.len())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .child(design::compact_action(
                                        "wf_btn_new_req",
                                        Some("icons/plus.svg"),
                                        "新建需求",
                                        true,
                                        false,
                                        false,
                                        Some("自动生成防冲突 REQ ID 并创建新需求".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.wf_show_create_form = !this.wf_show_create_form;
                                            cx.notify();
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        "wf_collapse_list_btn",
                                        "icons/chevron_left.svg",
                                        "收起需求列表以全宽浏览详情与命令",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.state_entity.update(cx, |s, cx| {
                                                s.settings.layout.workflow_list_collapsed = true;
                                                let _ = s.save_settings();
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(self.wf_search_input.clone())
                    .child(filter_bar),
            );

        if has_legacy {
            left_pane = left_pane.child(
                div()
                    .px_2()
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child("已兼容显示外部历史账本需求"),
                    )
                    .child(design::compact_action(
                        "wf_import_all_praxis",
                        Some("icons/arrow_down_to_line.svg"),
                        "一键导入",
                        false,
                        false,
                        false,
                        Some("幂等导入外部兼容账本记录至本地 GitSpace 工作流账本".into()),
                        theme,
                        cx,
                        |this, _, _, cx| this.import_praxis_async(None, cx),
                    )),
            );
        }
        left_pane = left_pane.child(req_list);

        // Right pane: create form OR selected requirement detail
        let mut right_pane = div()
            .id("wf_detail_scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3();

        if self.wf_show_create_form {
            right_pane = right_pane.child(
                design::elevated_card(theme)
                    .child(
                        div()
                            .text_size(theme.ui_text(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.colors.foreground.emphasis)
                            .child("新建跨仓需求"),
                    )
                    .child(
                        div()
                            .text_size(theme.ui_text(11.5))
                            .text_color(theme.colors.foreground.secondary)
                            .child("自动按日期生成防冲突 REQ-YYYYMMDD-NNN（同时扫描本地账本与外部兼容账本避免重号）。"),
                    )
                    .child(self.wf_new_short_input.clone())
                    .child(self.wf_new_domains_input.clone())
                    .child(self.wf_new_desc_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pt_1()
                            .child(design::compact_action(
                                "wf_create_submit",
                                Some("icons/check.svg"),
                                "确认创建需求",
                                true,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| this.create_requirement_async(cx),
                            ))
                            .child(design::compact_action(
                                "wf_create_cancel",
                                None,
                                "取消",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.wf_show_create_form = false;
                                    cx.notify();
                                },
                            )),
                    ),
            );
        } else if let Some(req) = self
            .wf_selected_req_id
            .as_deref()
            .and_then(|id| self.wf_requirements.iter().find(|r| r.req_id == id))
            .cloned()
        {
            let req_id_status = req.req_id.clone();
            let cur_status = req.status.clone();
            let req_id_acc = req.req_id.clone();
            let cur_acc = req.acceptance_status.clone();
            let req_id_review = req.req_id.clone();
            let ws_id_review = ws.config.id.clone();
            let matched_task = ws
                .overview
                .active_tasks
                .iter()
                .find(|t| t.req_id == req.req_id);
            let live_dirty = matched_task.map(|t| t.total_dirty_files).unwrap_or(0);
            let review_cta_label = if live_dirty > 0 {
                format!("智能审阅 ({live_dirty}改)")
            } else {
                "进入智能审阅".to_string()
            };
            let agent_target_dir = req
                .worktrees
                .first()
                .map(|w| w.worktree_path.clone())
                .unwrap_or_else(|| ws.config.root_dir.clone());
            let default_agent_name = settings
                .default_ai_agent()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| "AI 协同".to_string());

            let mut header_actions = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_wrap()
                .child(design::compact_action(
                    "wf_go_review",
                    Some("icons/eye.svg"),
                    review_cta_label,
                    true,
                    false,
                    false,
                    Some("围绕当前需求直接打开跨仓 AI Diff 审阅视图".into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.selected_req.insert(ws_id_review.clone(), req_id_review.clone());
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                        if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                            let _ = this.context.window.navigate(
                                &this.context.repository,
                                ViewTarget::Extension(cid),
                                cx,
                            );
                        }
                    },
                ))
                .child(design::compact_action(
                    "wf_launch_agent_hub",
                    Some(ICON_WORKSPACE_PATH),
                    format!("唤起 {default_agent_name}"),
                    false,
                    false,
                    false,
                    Some("在当前需求工作树中直接启动已配置的 AI Agent".into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        this.launch_agent_for_dir(agent_target_dir.clone(), cx);
                    },
                ))
                .child(design::compact_action(
                    "wf_go_hub",
                    Some(ICON_MATRIX_PATH),
                    "聚合工作台",
                    false,
                    false,
                    false,
                    Some("切换到聚合工作台查看多仓分支、发布矩阵与储藏".into()),
                    theme,
                    cx,
                    |this, _, _, cx| {
                        if let Ok(cid) = extension_id().contribution(WORKSPACE_HUB_VIEW) {
                            let _ = this.context.window.navigate(
                                &this.context.repository,
                                ViewTarget::Extension(cid),
                                cx,
                            );
                        }
                    },
                ))
                .child(design::compact_action(
                    "wf_go_history",
                    Some("icons/history.svg"),
                    "提交历史",
                    false,
                    false,
                    false,
                    Some("切换到当前仓的提交历史分支图".into()),
                    theme,
                    cx,
                    |this, _, _, cx| {
                        let _ = this.context.window.navigate(
                            &this.context.repository,
                            ViewTarget::History,
                            cx,
                        );
                    },
                ))
                .child(design::dropdown_trigger(
                    "wf_status_drop",
                    Some("icons/git_commit.svg"),
                    req.status_label_zh.clone(),
                    None,
                    false,
                    "点击更新需求生命周期状态（无工作树自动置已完成；有提交自动置验收中）",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        this.open_req_status_menu(
                            req_id_status.clone(),
                            cur_status.clone(),
                            bounds,
                            cx,
                        );
                    },
                ))
                .child(design::dropdown_trigger(
                    "wf_acc_drop",
                    Some("icons/shield_check.svg"),
                    req.acceptance_label_zh.clone(),
                    None,
                    false,
                    "更新人工验收状态",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        this.open_req_acceptance_menu(
                            req_id_acc.clone(),
                            cur_acc.clone(),
                            bounds,
                            cx,
                        );
                    },
                ));

            if req.source == "praxis_legacy" {
                let rid_imp = req.req_id.clone();
                header_actions = header_actions.child(design::compact_action(
                    "wf_import_one",
                    Some("icons/arrow_down_to_line.svg"),
                    "接管至 GitSpace",
                    false,
                    false,
                    false,
                    Some("将此外部历史账本需求导入本地 GitSpace 工作流账本".into()),
                    theme,
                    cx,
                    move |this, _, _, cx| this.import_praxis_async(Some(rid_imp.clone()), cx),
                ));
            }

            let mut head_card = design::flat_card(theme)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.5))
                                        .text_color(theme.colors.accent.foreground)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(req.req_id.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.colors.foreground.emphasis)
                                        .child(req.title.clone()),
                                ),
                        )
                        .child(header_actions),
                );

            if !req.description.trim().is_empty() {
                head_card = head_card.child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child(req.description.clone()),
                );
            }
            if !req.domains.is_empty() {
                let mut dom_row = div().flex().items_center().gap(px(6.0)).flex_wrap();
                for dom in &req.domains {
                    dom_row = dom_row.child(design::semantic_pill(
                        dom.clone(),
                        theme.colors.status.info,
                        theme,
                    ));
                }
                head_card = head_card.child(dom_row);
            }
            right_pane = right_pane.child(head_card);

            // Card 1.5: Requirement Associated Documents (Artifacts, Migrations, Test Reports, Docs)
            if settings.requirement_docs.enabled {
                let doc_cnt = self.wf_req_docs.len();
                let mut docs_card = design::flat_card(theme).child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(theme.ui_text(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(svg_icon("icons/file.svg", theme.colors.accent.foreground, px(13.5)))
                                .child(format!("需求关联文档 ({doc_cnt})")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(design::compact_action(
                                    "wf_docs_reload_btn",
                                    Some("icons/refresh.svg"),
                                    "重新扫描",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| this.reload_selected_req_docs_async(cx),
                                ))
                                .child(design::compact_action(
                                    "wf_docs_settings_btn",
                                    Some("icons/cog.svg"),
                                    "检索规则",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        if let Ok(cid) = extension_id().contribution(SETTINGS_WORKFLOW_PAGE) {
                                            let _ = this.context.window.open_settings_at(
                                                SettingsTarget::Extension(cid),
                                                cx,
                                            );
                                        }
                                    },
                                )),
                        ),
                );
                if self.wf_req_docs.is_empty() {
                    docs_card = docs_card.child(
                        div()
                            .text_size(theme.ui_text(11.5))
                            .text_color(theme.colors.foreground.secondary)
                            .child("未在当前配置的目录规则中发现该需求的文档产物（支持自定义目录与扩展名）。"),
                    );
                } else {
                    let mut chips = div()
                        .id("wf_req_docs_chips")
                        .max_h(px(72.0))
                        .overflow_y_scroll()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .flex_wrap();
                    for (d_idx, doc) in self.wf_req_docs.iter().enumerate() {
                        let is_sel = self.wf_selected_doc.as_ref() == Some(&doc.abs_path);
                        let p_click = doc.abs_path.clone();
                        let lbl = format!("[{}] {}", doc.category.label_zh(), doc.name);
                        chips = chips.child(design::compact_action(
                            format!("wf_req_doc_{d_idx}"),
                            Some("icons/file.svg"),
                            lbl,
                            false,
                            is_sel,
                            false,
                            Some(doc.rel_path.clone().into()),
                            theme,
                            cx,
                            move |this, _, _, cx| this.open_wf_doc_preview(p_click.clone(), cx),
                        ));
                    }
                    docs_card = docs_card.child(chips);

                    if let Some(sel_doc_path) = self.wf_selected_doc.clone() {
                        let p_edit = sel_doc_path.clone();
                        let p_finder = sel_doc_path.clone();
                        let ed_app = settings.external_editor_app.clone();
                        let preview = self
                            .wf_selected_doc_preview
                            .clone()
                            .unwrap_or_else(|| "正在读取文档预览…".to_string());
                        docs_card = docs_card.child(
                            div()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.colors.stroke.subtle)
                                .bg(theme.colors.surface.canvas)
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(5.0))
                                        .border_b_1()
                                        .border_color(theme.colors.stroke.subtle)
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(theme.ui_text(11.0))
                                                .text_color(theme.colors.foreground.secondary)
                                                .child(sel_doc_path.display().to_string()),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(design::compact_action(
                                                    "wf_doc_edit_ext",
                                                    Some("icons/open_external.svg"),
                                                    "编辑",
                                                    false,
                                                    false,
                                                    false,
                                                    Some(format!("用 {} 打开", app_display_name(&ed_app)).into()),
                                                    theme,
                                                    cx,
                                                    move |_, _, _, _| {
                                                        let _ = open_in_external_app(&ed_app, &p_edit);
                                                    },
                                                ))
                                                .child(design::compact_action(
                                                    "wf_doc_finder",
                                                    Some("icons/folder.svg"),
                                                    "访达",
                                                    false,
                                                    false,
                                                    false,
                                                    None,
                                                    theme,
                                                    cx,
                                                    move |_, _, _, _| {
                                                        let _ = std::process::Command::new("open")
                                                            .arg("-R")
                                                            .arg(&p_finder)
                                                            .spawn();
                                                    },
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("wf_req_doc_preview_body")
                                        .max_h(px(220.0))
                                        .overflow_y_scroll()
                                        .p_2()
                                        .text_size(theme.ui_text(11.5))
                                        .text_color(theme.colors.foreground.primary)
                                        .child(preview),
                                ),
                        );
                    }
                }
                right_pane = right_pane.child(docs_card);
            }

            // Card 2: Bound Worktrees + Embedded/External Terminal & Command Runner
            let mut wt_card = design::flat_card(theme).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(theme.ui_text(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.colors.foreground.emphasis)
                            .child(format!("关联工作树与终端命令 ({})", req.worktrees.len())),
                    )
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!(
                                "外部终端：{}",
                                app_display_name(&settings.external_terminal_app)
                            )),
                    ),
            );

            if req.worktrees.is_empty() {
                wt_card = wt_card.child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("该需求尚未绑定工作树，可在下方勾选子仓一键创建。"),
                );
            } else {
                let active_target_repo = self
                    .wf_cmd_target_repo
                    .clone()
                    .filter(|rid| req.worktrees.iter().any(|w| &w.repo_id == rid))
                    .or_else(|| req.worktrees.first().map(|w| w.repo_id.clone()));

                for (idx, wt) in req.worktrees.iter().enumerate() {
                    let is_cmd_target = active_target_repo.as_deref() == Some(wt.repo_id.as_str());
                    let wt_dir_term = wt.worktree_path.clone();
                    let ext_term = settings.external_terminal_app.clone();
                    let wt_dir_menu = wt.worktree_path.clone();
                    let rid_menu = wt.repo_id.clone();
                    let rid_sel = wt.repo_id.clone();
                    let ws_menu = ws.clone();
                    let repo_kind = ws
                        .config
                        .find_repo(&wt.repo_id)
                        .map(|r| r.kind.as_str())
                        .unwrap_or("default");
                    let ed_app = resolve_editor_for_repo_kind(&settings, repo_kind);
                    let wt_dir_ed = wt.worktree_path.clone();
                    let wt_dir_agent = wt.worktree_path.clone();
                    let default_agent_name = settings.default_ai_agent().map(|a| a.name.clone());

                    wt_card = wt_card.child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if is_cmd_target {
                                theme.colors.accent.foreground.opacity(0.45)
                            } else {
                                theme.colors.stroke.subtle
                            })
                            .bg(if is_cmd_target {
                                theme.colors.accent.subtle_background.opacity(0.45)
                            } else {
                                theme.colors.surface.canvas
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(design::semantic_pill(
                                                wt.repo_id.clone(),
                                                theme.colors.status.info,
                                                theme,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(theme.ui_text(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.colors.foreground.emphasis)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(wt.branch.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(11.0))
                                            .text_color(theme.colors.foreground.secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(wt.worktree_path.display().to_string()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(design::compact_action(
                                        format!("wf_wt_sel_{idx}"),
                                        None,
                                        if is_cmd_target { "命令目标" } else { "选为目标" },
                                        false,
                                        is_cmd_target,
                                        false,
                                        Some("选为下方快捷命令栏的执行目录".into()),
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            this.wf_cmd_target_repo = Some(rid_sel.clone());
                                            cx.notify();
                                        },
                                    ))
                                    .when_some(default_agent_name, |d, agent_lbl| {
                                        d.child(design::compact_action(
                                            format!("wf_wt_agent_{idx}"),
                                            Some("icons/terminal.svg"),
                                            agent_lbl.clone(),
                                            false,
                                            false,
                                            false,
                                            Some(format!("在该工作树中启动 {agent_lbl}").into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.launch_agent_for_dir(wt_dir_agent.clone(), cx);
                                            },
                                        ))
                                    })
                                    .child(design::icon_toolbar_btn(
                                        format!("wf_wt_term_{idx}"),
                                        "icons/terminal.svg",
                                        "在该工作树打开内置 GPU 终端",
                                        false,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            open_terminal_or_run_command(
                                                &wt_dir_term,
                                                None,
                                                &ext_term,
                                                &this.context.window,
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        format!("wf_wt_ed_{idx}"),
                                        "icons/open_external.svg",
                                        format!("使用 {} 打开工作树", app_display_name(&ed_app)),
                                        false,
                                        theme,
                                        cx,
                                        move |_, _, _, _| {
                                            let _ = open_in_external_app(&ed_app, &wt_dir_ed);
                                        },
                                    ))
                                    .child(design::dropdown_trigger(
                                        format!("wf_wt_cmd_menu_{idx}"),
                                        Some("icons/lightning.svg"),
                                        "命令",
                                        None,
                                        false,
                                        "运行编译/启动预设命令或用 cmux/软件打开",
                                        theme,
                                        cx,
                                        move |this, _, bounds, _, cx| {
                                            this.open_worktree_actions_menu(
                                                &ws_menu,
                                                &rid_menu,
                                                wt_dir_menu.clone(),
                                                bounds,
                                                cx,
                                            );
                                        },
                                    )),
                            ),
                    );
                }

                // Inline Saveable & Manageable Command Center for the chosen worktree
                if let Some(target_wt) = active_target_repo
                    .as_deref()
                    .and_then(|rid| req.worktrees.iter().find(|w| w.repo_id == rid))
                {
                    let repo_cfg = ws.config.find_repo(&target_wt.repo_id);
                    let r_kind = repo_cfg.map(|r| r.kind.as_str()).unwrap_or("default");
                    let t_cmds = repo_cfg.map(|r| r.typecheck_commands.as_slice()).unwrap_or(&[]);
                    let s_cmds = repo_cfg
                        .map(|r| r.worktree_setup_commands.as_slice())
                        .unwrap_or(&[]);
                    let resolved_presets = settings.resolve_commands_for_repo(
                        Some(&ws.config.id),
                        Some(&target_wt.repo_id),
                        r_kind,
                        t_cmds,
                        s_cmds,
                    );
                    let ext_term_bar = settings.external_terminal_app.clone();
                    let ext_disp = {
                        let d = app_display_name(&ext_term_bar);
                        if d.is_empty() { "Terminal".to_string() } else { d }
                    };

                    let mut preset_row = div().flex().items_center().gap(px(6.0)).flex_wrap();
                    for (p_idx, resolved) in resolved_presets.into_iter().take(10).enumerate() {
                        let preset = resolved.preset.clone();
                        let cwd = target_wt.worktree_path.clone();
                        let cmd = preset.command.clone();
                        let lbl = preset.label.clone();
                        let run_target = preset.target;
                        let ext = ext_term_bar.clone();
                        let res_for_menu = resolved.clone();
                        let cwd_for_menu = target_wt.worktree_path.clone();
                        let ext_for_menu = ext_term_bar.clone();
                        let chip_label = if run_target == CommandRunTarget::External {
                            format!("{} · {ext_disp}", preset.label)
                        } else {
                            preset.label.clone()
                        };
                        let icon = if preset.pinned {
                            "icons/pin.svg"
                        } else if run_target == CommandRunTarget::External {
                            "icons/open_external.svg"
                        } else {
                            "icons/lightning.svg"
                        };
                        let tip = format!(
                            "[{}] {}\n左键立即在{}执行 · 右键可编辑/置顶/切换终端/删除",
                            resolved.scope.badge_zh(),
                            preset.command,
                            if run_target == CommandRunTarget::External {
                                ext_disp.as_str()
                            } else {
                                "内置终端"
                            }
                        );
                        preset_row = preset_row.child(
                            design::compact_action(
                                format!("wf_preset_run_{p_idx}"),
                                Some(icon),
                                chip_label,
                                false,
                                preset.pinned,
                                false,
                                Some(tip.into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    execute_worktree_command(
                                        &cwd,
                                        Some(&cmd),
                                        Some(&lbl),
                                        run_target,
                                        &ext,
                                        &this.context.window,
                                        cx,
                                    );
                                },
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_preset_chip_menu(
                                        res_for_menu.clone(),
                                        cwd_for_menu.clone(),
                                        ext_for_menu.clone(),
                                        e.position,
                                        cx,
                                    );
                                }),
                            ),
                        );
                    }

                    let cwd_custom = target_wt.worktree_path.clone();
                    let ext_custom = ext_term_bar.clone();
                    let cwd_hist = target_wt.worktree_path.clone();
                    let ext_hist = ext_term_bar.clone();
                    let cwd_cmux = target_wt.worktree_path.clone();
                    let ext_cmux = ext_term_bar.clone();
                    let run_target_now = self.wf_cmd_run_target;
                    let target_repo_label = target_wt.repo_id.clone();
                    let ws_id_save = ws.config.id.clone();
                    let repo_id_save = target_wt.repo_id.clone();
                    let repo_kind_save = r_kind.to_string();
                    let recent_cnt = settings.recent_commands.len();

                    let mut cmd_block = div()
                        .mt_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.colors.foreground.secondary)
                                                .child(format!(
                                                    "快捷命令执行（当前目录：{} · 右键命令芯片可编辑/删除）",
                                                    target_wt.repo_id
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(design::compact_action(
                                            "wf_toggle_run_target",
                                            Some(if run_target_now == CommandRunTarget::External {
                                                "icons/open_external.svg"
                                            } else {
                                                "icons/terminal.svg"
                                            }),
                                            if run_target_now == CommandRunTarget::External {
                                                format!("执行终端：{ext_disp}")
                                            } else {
                                                "执行终端：内置终端".to_string()
                                            },
                                            false,
                                            run_target_now == CommandRunTarget::External,
                                            false,
                                            Some("点击切换自定义命令默认在内置终端还是外部终端 (cmux) 运行".into()),
                                            theme,
                                            cx,
                                            |this, _, _, cx| {
                                                this.wf_cmd_run_target = this.wf_cmd_run_target.toggle();
                                                cx.notify();
                                            },
                                        ))
                                        .child(design::compact_action(
                                            "wf_open_ext_term",
                                            Some("icons/open_external.svg"),
                                            format!("在 {ext_disp} 打开"),
                                            false,
                                            false,
                                            false,
                                            Some(format!("在外部终端 {ext_disp} 打开此工作树目录").into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                execute_worktree_command(
                                                    &cwd_cmux,
                                                    None,
                                                    Some(&target_repo_label),
                                                    CommandRunTarget::External,
                                                    &ext_cmux,
                                                    &this.context.window,
                                                    cx,
                                                );
                                            },
                                        )),
                                ),
                        )
                        .child(preset_row)
                        .child({
                            let cwd_enter = cwd_custom.clone();
                            let ext_enter = ext_custom.clone();
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .capture_key_down(cx.listener(
                                            move |this, e: &KeyDownEvent, _, cx| {
                                                if e.keystroke.key == "enter" {
                                                    cx.stop_propagation();
                                                    let cmd = this
                                                        .wf_custom_cmd_input
                                                        .read(cx)
                                                        .text()
                                                        .trim()
                                                        .to_string();
                                                    if !cmd.is_empty() {
                                                        let title = GitSpaceSettings::suggest_label_for_command(&cmd);
                                                        execute_worktree_command(
                                                            &cwd_enter,
                                                            Some(cmd.as_str()),
                                                            Some(&title),
                                                            this.wf_cmd_run_target,
                                                            &ext_enter,
                                                            &this.context.window,
                                                            cx,
                                                        );
                                                    }
                                                } else if e.keystroke.key == "escape" && this.wf_show_save_cmd {
                                                    cx.stop_propagation();
                                                    this.wf_show_save_cmd = false;
                                                    this.wf_cmd_editing = None;
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                        .child(self.wf_custom_cmd_input.clone()),
                                )
                                .child(design::dropdown_trigger(
                                    "wf_recent_cmds",
                                    Some("icons/clock.svg"),
                                    if recent_cnt > 0 {
                                        format!("历史 ({recent_cnt})")
                                    } else {
                                        "历史".to_string()
                                    },
                                    None,
                                    false,
                                    "从最近运行过的命令中快速回填",
                                    theme,
                                    cx,
                                    move |this, _, bounds, _, cx| {
                                        this.open_recent_commands_menu(
                                            cwd_hist.clone(),
                                            ext_hist.clone(),
                                            bounds,
                                            cx,
                                        );
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_toggle_save_cmd",
                                    Some("icons/disk.svg"),
                                    "保存常用",
                                    false,
                                    self.wf_show_save_cmd,
                                    false,
                                    Some("将当前命令持久化保存为常用预设，支持按仓或按技术栈复用".into()),
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_show_save_cmd = !this.wf_show_save_cmd;
                                        if this.wf_show_save_cmd {
                                            let cur_cmd =
                                                this.wf_custom_cmd_input.read(cx).text().trim().to_string();
                                            let cur_lbl =
                                                this.wf_cmd_label_input.read(cx).text().trim().to_string();
                                            if cur_lbl.is_empty() && !cur_cmd.is_empty() {
                                                let suggested =
                                                    GitSpaceSettings::suggest_label_for_command(&cur_cmd);
                                                this.wf_cmd_label_input
                                                    .update(cx, |i, cx| i.set_text(suggested, cx));
                                            }
                                        } else {
                                            this.wf_cmd_editing = None;
                                        }
                                        cx.notify();
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_run_custom_cmd",
                                    Some("icons/terminal.svg"),
                                    "运行命令",
                                    true,
                                    false,
                                    false,
                                    Some("立即在当前工作树终端中执行并记入历史".into()),
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        let cmd = this
                                            .wf_custom_cmd_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_string();
                                        let title = (!cmd.is_empty())
                                            .then(|| GitSpaceSettings::suggest_label_for_command(&cmd));
                                        execute_worktree_command(
                                            &cwd_custom,
                                            (!cmd.is_empty()).then_some(cmd.as_str()),
                                            title.as_deref(),
                                            this.wf_cmd_run_target,
                                            &ext_custom,
                                            &this.context.window,
                                            cx,
                                        );
                                    },
                                ))
                        });

                    if self.wf_show_save_cmd {
                        let save_to_repo = self.wf_cmd_save_to_repo;
                        let is_edit = self.wf_cmd_editing.is_some();
                        cmd_block = cmd_block.child(
                            div()
                                .p_2()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.colors.accent.foreground.opacity(0.35))
                                .bg(theme.colors.accent.subtle_background.opacity(0.35))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .flex_wrap()
                                .capture_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                                    if e.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.wf_show_save_cmd = false;
                                        this.wf_cmd_editing = None;
                                        cx.notify();
                                    }
                                }))
                                .child(div().w(px(210.0)).child(self.wf_cmd_label_input.clone()))
                                .child(design::compact_action(
                                    "wf_save_scope_repo",
                                    None,
                                    format!("仅当前仓 ({}/{})", ws.config.id, target_wt.repo_id),
                                    false,
                                    save_to_repo,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_cmd_save_to_repo = true;
                                        cx.notify();
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_save_scope_stack",
                                    None,
                                    format!("同技术栈 ({r_kind})"),
                                    false,
                                    !save_to_repo,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_cmd_save_to_repo = false;
                                        cx.notify();
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_save_cmd_confirm",
                                    Some("icons/check.svg"),
                                    if is_edit { "更新预设" } else { "确认保存" },
                                    true,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.save_current_command_preset(
                                            &ws_id_save,
                                            &repo_id_save,
                                            &repo_kind_save,
                                            cx,
                                        );
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_save_cmd_cancel",
                                    None,
                                    "取消",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_show_save_cmd = false;
                                        this.wf_cmd_editing = None;
                                        cx.notify();
                                    },
                                )),
                        );
                    }

                    wt_card = wt_card.child(cmd_block);

                    // Multi-repo Compound Run orchestration bar (when REQ binds 2+ repos or saved groups exist).
                    let saved_compounds = settings.compound_commands_for_workspace(&ws.config.id);
                    if req.worktrees.len() >= 2 || !saved_compounds.is_empty() {
                        let mut repo_dirs: std::collections::BTreeMap<String, PathBuf> =
                            std::collections::BTreeMap::new();
                        for r in &ws.overview.repositories {
                            if r.exists {
                                repo_dirs.insert(r.repo_id.clone(), r.abs_path.clone());
                            }
                        }
                        let mut bound_pairs: Vec<(String, String)> = Vec::new();
                        for wt in &req.worktrees {
                            if wt.worktree_path.is_dir() {
                                repo_dirs.insert(wt.repo_id.clone(), wt.worktree_path.clone());
                            }
                            let rk = ws
                                .config
                                .find_repo(&wt.repo_id)
                                .map(|r| r.kind.clone())
                                .unwrap_or_else(|| "default".to_string());
                            bound_pairs.push((wt.repo_id.clone(), rk));
                        }
                        let synth_group = settings.synthesize_compound_group_for_repos(
                            &ws.config.id,
                            &bound_pairs,
                            None,
                            self.wf_cmd_run_target,
                        );
                        let ext_cmp = settings.external_terminal_app.clone();

                        let mut compound_chips = div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .flex_wrap();

                        if synth_group.steps.len() >= 2 {
                            let grp_run = synth_group.clone();
                            let dirs_run = repo_dirs.clone();
                            let ext_run = ext_cmp.clone();
                            let step_tip = synth_group
                                .steps
                                .iter()
                                .map(|s| format!("[{}] {}", s.repo_id, s.command))
                                .collect::<Vec<_>>()
                                .join("\n");
                            compound_chips = compound_chips.child(design::compact_action(
                                "wf_compound_run_auto",
                                Some("icons/lightning.svg"),
                                format!("一键{}", synth_group.label),
                                true,
                                false,
                                false,
                                Some(format!("同时在多个工作树启动：\n{step_tip}").into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    execute_compound_group(
                                        &grp_run,
                                        &dirs_run,
                                        Some(this.wf_cmd_run_target),
                                        &ext_run,
                                        &this.context.window,
                                        cx,
                                    );
                                },
                            ));

                            let ws_save = ws.config.id.clone();
                            let pairs_save = bound_pairs.clone();
                            let active_rid = target_wt.repo_id.clone();
                            compound_chips = compound_chips.child(design::compact_action(
                                "wf_compound_save_auto",
                                Some("icons/disk.svg"),
                                "保存联调组",
                                false,
                                false,
                                false,
                                Some("将当前多仓命令组合保存为可复用联调组".into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    let cur_cmd = this
                                        .wf_custom_cmd_input
                                        .read(cx)
                                        .text()
                                        .trim()
                                        .to_string();
                                    let ov = (!cur_cmd.is_empty())
                                        .then_some((active_rid.as_str(), cur_cmd.as_str()));
                                    let grp = this.state_entity.read(cx).settings.synthesize_compound_group_for_repos(
                                        &ws_save,
                                        &pairs_save,
                                        ov,
                                        this.wf_cmd_run_target,
                                    );
                                    let lbl = grp.label.clone();
                                    this.state_entity.update(cx, |s, cx| {
                                        s.settings.upsert_compound_command(&ws_save, grp);
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    let _ = this.context.window.notify(
                                        format!("已保存跨仓联调组：{lbl}"),
                                        cx,
                                    );
                                },
                            ));
                        }

                        for (c_idx, grp) in saved_compounds.into_iter().enumerate() {
                            let grp_click = grp.clone();
                            let grp_rc = grp.clone();
                            let dirs_c = repo_dirs.clone();
                            let dirs_rc = repo_dirs.clone();
                            let ext_c = ext_cmp.clone();
                            let ext_rc = ext_cmp.clone();
                            let ws_del = ws.config.id.clone();
                            let tip_steps = grp
                                .steps
                                .iter()
                                .map(|s| format!("[{}] {}", s.repo_id, s.command))
                                .collect::<Vec<_>>()
                                .join("\n");
                            compound_chips = compound_chips.child(
                                div()
                                    .id(format!("wf_compound_saved_{c_idx}"))
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme.colors.accent.foreground.opacity(0.35))
                                    .bg(theme.colors.accent.subtle_background.opacity(0.6))
                                    .hover_style(move |s| {
                                        s.bg(theme.colors.accent.subtle_background)
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(theme.ui_text(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.accent.foreground)
                                    .gitcomet_tooltip(
                                        theme,
                                        format!(
                                            "{}（{} 仓）\n{}\n左键一键启动 · 右键切换 cmux 或删除",
                                            grp.label,
                                            grp.steps.len(),
                                            tip_steps
                                        )
                                        .into(),
                                    )
                                    .child(svg_icon(
                                        "icons/swap.svg",
                                        theme.colors.accent.foreground,
                                        px(11.5),
                                    ))
                                    .child(format!("{} ({}仓)", grp.label, grp.steps.len()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        execute_compound_group(
                                            &grp_click,
                                            &dirs_c,
                                            None,
                                            &ext_c,
                                            &this.context.window,
                                            cx,
                                        );
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let g_emb = grp_rc.clone();
                                            let g_ext = grp_rc.clone();
                                            let d_emb = dirs_rc.clone();
                                            let d_ext = dirs_rc.clone();
                                            let ex_e = ext_rc.clone();
                                            let ex_x = ext_rc.clone();
                                            let win_e = this.context.window.clone();
                                            let win_x = this.context.window.clone();
                                            let st_del = this.state_entity.clone();
                                            let ws_d = ws_del.clone();
                                            let gid_d = grp_rc.id.clone();
                                            let items = vec![
                                                HostedMenuItem::Header(
                                                    format!("跨仓联调组 · {}", grp_rc.label).into(),
                                                ),
                                                HostedMenuItem::action(HostedAction::new(
                                                    "全部在内置终端启动",
                                                    move |cx| {
                                                        execute_compound_group(
                                                            &g_emb,
                                                            &d_emb,
                                                            Some(CommandRunTarget::Embedded),
                                                            &ex_e,
                                                            &win_e,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                                .with_icon("icons/terminal.svg"),
                                                HostedMenuItem::action(HostedAction::new(
                                                    format!(
                                                        "全部在 {} 新页签启动",
                                                        app_display_name(&ext_rc)
                                                    ),
                                                    move |cx| {
                                                        execute_compound_group(
                                                            &g_ext,
                                                            &d_ext,
                                                            Some(CommandRunTarget::External),
                                                            &ex_x,
                                                            &win_x,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                                .with_icon("icons/open_external.svg"),
                                                HostedMenuItem::Separator,
                                                HostedMenuItem::action(HostedAction::new(
                                                    "删除此联调组",
                                                    move |cx| {
                                                        st_del.update(cx, |s, cx| {
                                                            s.settings.remove_compound_command(
                                                                &ws_d, &gid_d,
                                                            );
                                                            let _ = s.save_settings();
                                                            cx.notify();
                                                        });
                                                    },
                                                ))
                                                .with_icon("icons/trash.svg"),
                                            ];
                                            let _ = this.context.window.open_menu(
                                                e.position,
                                                items,
                                                cx,
                                            );
                                        }),
                                    ),
                            );
                        }

                        wt_card = wt_card.child(
                            div()
                                .mt(px(4.0))
                                .pt(px(8.0))
                                .border_t_1()
                                .border_color(theme.colors.stroke.subtle)
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.colors.foreground.secondary)
                                        .child("跨仓一键联调编排（按需同时拉起多工作树服务与构建 · 右键联调组可切 cmux/删除）"),
                                )
                                .child(compound_chips),
                        );
                    }
                }
            }
            right_pane = right_pane.child(wt_card);

            // Card 3: Create Multi-Repo Worktrees for this Requirement
            let bound_ids: BTreeSet<&str> = req.worktrees.iter().map(|w| w.repo_id.as_str()).collect();
            let mut repo_chips = div().flex().items_center().gap(px(6.0)).flex_wrap();
            for repo in &ws.config.repositories {
                let already_bound = bound_ids.contains(repo.id.as_str());
                let checked = self.wf_selected_repos.contains(&repo.id);
                let rid = repo.id.clone();
                let lbl = if already_bound {
                    format!("✓ {} ({})", repo.id, repo.name)
                } else {
                    format!("{} ({})", repo.id, repo.name)
                };
                repo_chips = repo_chips.child(design::compact_action(
                    format!("wf_pick_repo_{}", repo.id),
                    None,
                    lbl,
                    false,
                    checked,
                    false,
                    Some(format!("模板分支：{:?}", repo.template_branches).into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        if !this.wf_selected_repos.remove(&rid) {
                            this.wf_selected_repos.insert(rid.clone());
                        }
                        this.wf_preview = None;
                        cx.notify();
                    },
                ));
            }

            let req_for_preview = req.clone();
            let rid_for_create = req.req_id.clone();
            let mut create_wt_card = design::flat_card(theme)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(theme.ui_text(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child("为该需求新建隔离跨仓工作树"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(design::compact_action(
                                    "wf_preview_wts",
                                    Some("icons/eye.svg"),
                                    "预览目录与分支",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.preview_worktrees_async(req_for_preview.clone(), cx);
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_confirm_create_wts",
                                    Some("icons/git_worktree.svg"),
                                    "确认创建工作树",
                                    true,
                                    false,
                                    false,
                                    Some("自动同步模板、创建隔离分支与工作树并复制本地配置".into()),
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.create_worktrees_async(rid_for_create.clone(), cx);
                                    },
                                )),
                        ),
                )
                .child(repo_chips);

            if let Some(ref plan) = self.wf_preview {
                if plan.req_id == req.req_id {
                    let mut preview_box = div()
                        .mt_1()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(theme.colors.surface.canvas)
                        .border_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(theme.ui_text(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("任务目录：{}", plan.task_dir.display())),
                        );
                    for item in &plan.items {
                        let warn_text = if item.warnings.is_empty() {
                            format!("基于 {} · 就绪", item.base_branch)
                        } else {
                            item.warnings.join("；")
                        };
                        preview_box = preview_box.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(theme.ui_text(11.5))
                                .child(format!("{} → {}", item.repo_id, item.branch))
                                .child(design::semantic_pill(
                                    warn_text,
                                    if item.ready {
                                        theme.colors.status.success
                                    } else {
                                        theme.colors.status.warning
                                    },
                                    theme,
                                )),
                        );
                    }
                    create_wt_card = create_wt_card.child(preview_box);
                }
            }
            right_pane = right_pane.child(create_wt_card);

            // Card 4: Artifacts (if any)
            if !req.artifacts.is_empty() {
                let mut art_card = design::flat_card(theme).child(
                    div()
                        .text_size(theme.ui_text(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.emphasis)
                        .child(format!("已登记产出物与验证证据 ({})", req.artifacts.len())),
                );
                for (a_idx, art) in req.artifacts.iter().enumerate() {
                    let abs = ws.config.root_dir.join(&art.rel_path);
                    let ed = settings.external_editor_app.clone();
                    art_card = art_card.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(theme.ui_text(12.0))
                                    .child(format!("[{}] {} — {}", art.kind, art.rel_path, art.summary)),
                            )
                            .child(design::icon_toolbar_btn(
                                format!("wf_art_open_{a_idx}"),
                                "icons/open_external.svg",
                                "用默认编辑器打开",
                                false,
                                theme,
                                cx,
                                move |_, _, _, _| {
                                    let _ = open_in_external_app(&ed, &abs);
                                },
                            )),
                    );
                }
                right_pane = right_pane.child(art_card);
            }
        } else {
            right_pane = right_pane.child(
                div()
                    .p_6()
                    .text_size(theme.ui_text(13.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("在左侧选择一条需求，或点击「新建需求」创建跨仓任务与隔离工作树。"),
            );
        }

        let mut row = div().flex_1().min_h_0().flex();
        if wf_list_collapsed {
            row = row.child(design::collapsed_pane_rail(
                "wf_expand_list_rail",
                "icons/git_worktree.svg",
                format!("展开需求列表 ({})", self.wf_requirements.len()),
                Some(self.wf_requirements.len()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.workflow_list_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == WorkspaceSplitKey::WorkflowList);
            row = row.child(left_pane).child(design::vertical_resize_splitter(
                "wf_list_splitter",
                WorkspaceSplitKey::WorkflowList,
                200.0,
                560.0,
                296.0,
                dragging,
                theme,
                cx,
                |this, cx| this.state_entity.read(cx).settings.layout.workflow_list_width,
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.workflow_list_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.workflow_list_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        }
        row.child(right_pane).into_any_element()
    }
}
