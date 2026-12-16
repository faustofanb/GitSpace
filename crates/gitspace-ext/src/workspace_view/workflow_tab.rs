use super::*;
use gitcomet_ui_kit::icons::svg_icon;

impl AiWorkspaceView {
    /// Render the requirement list and either its draft editor or selected detail.
    pub(super) fn render_workflow_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let settings = self.state_entity.read(cx).settings.clone();
        let query=self.wf_search_input.read(cx).text().trim().to_lowercase();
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
                            if this.wf_selected_req_id.as_ref() != Some(&rid) {
                                this.select_command_repo(None, cx);
                            }
                            this.wf_selected_req_id = Some(rid.clone());
                            this.wf_show_create_form = false;
                            this.wf_preview = None;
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
                                        .child(crate::search_text::matched_text(req.req_id.clone(),&query,theme)),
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
                                .child(crate::search_text::matched_text(req.short_name.clone(),&query,theme)),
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
                                        Some("自动生成需求编号并创建新需求".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| this.toggle_new_requirement(cx),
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
                    .child(div().flex().items_center().gap_1()
                        .child(div().min_w_0().flex_1().child(self.wf_search_input.clone()))
                        .when(!query.is_empty(),|row|row.child(design::compact_action(
                            "wf_clear_query",None,"清除",false,false,false,None,theme,cx,|this,_,_,cx|{
                                this.wf_search_input.update(cx,|input,cx| input.set_text(String::new(),cx));
                                this.reload_workflow_async(cx);
                            }))))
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
                            .child(format!(
                                "自动编号：{}YYYYMMDD-NNN。说明可直接编辑，取消后保留草稿。",
                                settings.workflow_rule.req_id_prefix,
                            )),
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

            // Commands remain reachable even when a task has many documents or linked trees.
            right_pane = right_pane.child(self.command_panel(ws, &req.worktrees, &settings, cx));
            if !req.worktrees.is_empty() {
                right_pane = right_pane.child(self.worktree_list(ws, &req.worktrees, &settings, cx));
            }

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
                            .child("暂无关联文档，可调整检索规则。"),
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
                                .child("新建工作树"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(design::compact_action(
                                    "wf_preview_wts",
                                    Some("icons/eye.svg"),
                                    "预览",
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
                                    "确认创建",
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
                    .child("选择或新建需求以管理工作树。也可直接运行命令。"),
            );
            right_pane = right_pane.child(self.command_panel(ws, &[], &settings, cx));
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
