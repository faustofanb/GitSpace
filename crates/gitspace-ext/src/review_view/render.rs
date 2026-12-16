use super::*;

/// Show explicit pending and skipped states in both tree and flat file lists.
fn review_marker(status: FileReviewStatus, theme: AppTheme) -> impl IntoElement {
    let (label, color) = match status {
        FileReviewStatus::Pending => ("复核", theme.colors.status.warning.foreground),
        FileReviewStatus::Skipped => ("跳过", theme.colors.foreground.secondary),
        FileReviewStatus::Reviewed => ("已审", theme.colors.status.success.foreground),
        FileReviewStatus::Unreviewed => ("未审", theme.colors.foreground.secondary),
    };
    div().text_size(theme.ui_text(10.5)).text_color(color).child(label)
}

use crate::search_text::matched_text;

impl Render for AiReviewView {
    /// Draw the review workspace, including per-file decisions and the independent commit drawer.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.window.theme(cx);
        let workdir = self.context.repository.workdir().to_path_buf();
        let (
            task_count,
            external_editor,
            req_docs_enabled,
            highlight_staged,
            commit_preset_label,
        ) = {
            let s = self.state_entity.read(cx);
            let cnt = s
                .workspace_for_path(&workdir)
                .map(|ws| ws.overview.active_tasks.len())
                .unwrap_or(0);
            (
                cnt,
                s.settings.external_editor_app.clone(),
                s.settings.requirement_docs.enabled,
                s.settings.review_highlight_staged_files,
                s.settings.commit_message_preset.label_zh(),
            )
        };

        // 1. Single 36px calm top command bar (zero wrapping, zero duplicate tabs).
        let (active_req_label, active_req_tooltip) = self
            .bundle
            .as_ref()
            .map(|b| {
                let title = b.title.trim();
                let label = if title.is_empty() || title == b.req_id {
                    b.req_id.clone()
                } else {
                    format!("{} · {}", b.req_id, title)
                };
                let mut repo_names: Vec<&str> = Vec::new();
                for g in &b.groups {
                    for f in &g.files {
                        if !repo_names.contains(&f.repo_id.as_str()) {
                            repo_names.push(f.repo_id.as_str());
                        }
                    }
                }
                let repo_str = if repo_names.is_empty() {
                    "-".to_string()
                } else {
                    repo_names.join(" + ")
                };
                let tip = if title.is_empty() {
                    format!(
                        "需求：{}\n涉及仓库：{}（{} 个改动文件）\n点击切换跨仓需求或配置聚合规则",
                        b.req_id, repo_str, b.total_files
                    )
                } else {
                    format!(
                        "{} · {}\n涉及仓库：{}（{} 个改动文件）\n点击切换跨仓需求或配置聚合规则",
                        b.req_id, title, repo_str, b.total_files
                    )
                };
                (label, tip)
            })
            .unwrap_or_else(|| {
                let lbl = if task_count > 0 {
                    format!("选择需求 ({task_count})")
                } else {
                    "无活跃需求".to_string()
                };
                (lbl, "切换当前审阅的跨仓需求（或配置聚合规则）".to_string())
            });
        let dirty_badge = self.bundle.as_ref().map(|b| {
            (
                SharedString::from(format!("{} 改", b.total_files)),
                if b.total_files > 0 {
                    theme.colors.status.warning
                } else {
                    theme.colors.status.success
                },
            )
        });

        let scope_short = match self.scope {
            ReviewScope::WorkingTree => "工作区",
            ReviewScope::StagedOnly => "已暂存",
            ReviewScope::NetAgainstTemplate => "相对模板",
        };
        let view_summary = format!("{} · {}", self.grouping.label_zh(), scope_short);
        let risk_n = self
            .risk_audit
            .as_ref()
            .map(|r| r.critical_count + r.warning_count)
            .unwrap_or(0);
        let active_anns = self
            .task_annotations
            .iter()
            .filter(|a| a.status != AnnotationStatus::Resolved)
            .count();

        let mut left_cluster = div()
            .flex_1()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .overflow_hidden()
            .child(design::icon_toolbar_btn(
                "toggle_sidebar_list",
                "icons/side_panel_left.svg",
                if self.show_file_list { "收起文件列表" } else { "展开文件列表" },
                self.show_file_list,
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_file_list = !this.show_file_list;
                    let collapsed = !this.show_file_list;
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.review_tree_collapsed = collapsed;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    cx.notify();
                },
            ))
            .child(design::dropdown_trigger_sized(
                "review_task_picker",
                Some("icons/git_worktree.svg"),
                active_req_label,
                dirty_badge,
                true,
                380.0,
                active_req_tooltip,
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_task_menu(bounds, cx),
            ));

        if !self.commit_repos.is_empty() {
            left_cluster = left_cluster.child(design::compact_action(
                "review_pick_branches", Some("icons/git_commit.svg"), "优选到推送分支",
                false, self.pick_panel.is_some(), false,
                Some("预览各仓尚未优选的工作树提交，逐仓确认".into()), theme, cx,
                |this, _, _, cx| this.toggle_picks(cx),
            ));
        }

        if let Some(praxis) = self.bundle.as_ref().and_then(|b| b.praxis.as_ref()) {
            let p_lbl = format!("需求 · {}", praxis.status_label_zh);
            left_cluster = left_cluster.child(design::compact_action(
                "toggle_praxis_drawer",
                Some("icons/file.svg"),
                p_lbl,
                false,
                self.show_praxis_drawer,
                false,
                Some("展开 / 收起需求描述、约束、实施计划与关联工作树".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_praxis_drawer = !this.show_praxis_drawer;
                    cx.notify();
                },
            ));
        }

        if req_docs_enabled && self.bundle.is_some() {
            let doc_cnt = self.req_docs.len();
            let doc_lbl = if doc_cnt > 0 {
                format!("文档 ({doc_cnt})")
            } else {
                "文档".to_string()
            };
            left_cluster = left_cluster.child(design::compact_action(
                "toggle_req_docs_drawer",
                Some("icons/file.svg"),
                doc_lbl,
                false,
                self.show_docs_drawer,
                false,
                Some("查看当前需求的关联文档、变更说明、数据库迁移与测试报告".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_docs_drawer = !this.show_docs_drawer;
                    cx.notify();
                },
            ));
        }

        if let Some(turn_no) = self.selected_turn_filter {
            left_cluster = left_cluster.child(design::compact_action(
                "clear_turn_filter_pill",
                Some("icons/clock.svg"),
                format!("仅看 Turn #{turn_no} 增量 ×"),
                true,
                false,
                false,
                Some("当前正在查看该轮 AI 增量改动，点击返回全部工作区改动".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.selected_turn_filter = None;
                    this.reload_bundle(cx);
                },
            ));
        }

        if self.is_loading_bundle || self.is_busy_op {
            left_cluster = left_cluster.child(design::busy_spinner(
                "review_busy_spin",
                theme.colors.accent.foreground,
                13.0,
            ));
        }

        let right_cluster = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::dropdown_trigger(
                "review_view_opts",
                Some("icons/list_groups.svg"),
                view_summary,
                self.use_difftastic.then(|| (SharedString::from("语义"), theme.colors.status.info)),
                false,
                "切换对比范围、文件分组、语义对比与过滤",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_view_options_menu(bounds, cx),
            ))
            .child(design::toolbar_divider(theme))
            .child(design::alert_pill_btn(
                "toggle_risk_audit",
                "icons/shield_alert.svg",
                risk_n,
                self.show_risk_audit,
                if self.risk_audit.as_ref().is_some_and(|r| r.critical_count > 0) {
                    theme.colors.status.danger
                } else {
                    theme.colors.status.warning
                },
                format!("AI 静态风险体检（{risk_n} 项）"),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_risk_audit = !this.show_risk_audit;
                    cx.notify();
                },
            ))
            .child(design::alert_pill_btn(
                "toggle_ann_bar",
                "icons/pin.svg",
                active_anns,
                self.show_annotations_bar,
                theme.colors.status.info,
                format!("跨仓行间批注总览（{active_anns} 条未关闭）"),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_annotations_bar = !this.show_annotations_bar;
                    cx.notify();
                },
            ))
            .child(design::toolbar_divider(theme))
            .child(design::dropdown_trigger(
                "review_ai_menu",
                Some("icons/copy.svg"),
                "AI 协同",
                None,
                false,
                "复制 AI 交接包、拍轮次快照、打开轮次时间线",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_ai_actions_menu(bounds, cx),
            ));

        let top_bar = div()
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .px_3()
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .bg(theme.colors.surface.chrome)
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(left_cluster)
            .child(right_cluster);

        // 2. Resizable Left File Panel (Compact Directory Tree + Flat fallback) + Collapsible Human Commit Drawer.
        let query_lower = self.filter_input.read(cx).text().trim().to_lowercase();
        let review_tree_w = self.state_entity.read(cx).settings.layout.review_tree_width;
        let review_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .review_tree_collapsed;
        self.show_file_list = !review_collapsed;

        let mut main_split = div().flex_1().min_h_0().flex();
        if self.show_file_list {
            let mut left_panel = div()
                .w(px(review_tree_w))
                .flex_shrink_0()
                .h_full()
                .bg(theme.colors.surface.canvas)
                .flex()
                .flex_col()
                .text_size(theme.ui_text(12.0));

            let repo_id = self.commit_target.as_ref().map(|t|t.repo_id.as_str()).unwrap_or("");
            left_panel = left_panel.child(div().flex().items_center().gap_1().px_2().pt_1()
                .child(design::dropdown_trigger_sized("review_repo_picker",None,
                    format!("审阅 · {repo_id}"),None,true,(review_tree_w-110.0).max(80.0),
                    "切换审阅和提交仓库，保留各仓提交草稿",theme,cx,
                    |this,_,bounds,_,cx|this.open_commit_repo_menu(bounds,cx)))
                .child(design::compact_action("review_debug_toggle",None,"联调命令",false,self.debug_visible,false,
                    Some("显示各仓命令和工作目录".into()),theme,cx,|this,_,_,cx| {
                        if this.pick_panel.is_some() {
                            this.toggle_picks(cx);
                            this.debug_visible = true;
                        } else {
                            this.debug_visible = !this.debug_visible;
                        }
                        cx.notify();
                    })));
            // Compact search bar + tree/flat toggle + expand/collapse + unreviewed filter.
            let any_dir_collapsed = !self.collapsed_dirs.is_empty();
            let mut search_row = div()
                .px_2()
                .pt_2()
                .pb_1()
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(div().flex_1().min_w_0().child(self.filter_input.clone()))
                .child(design::icon_toolbar_btn(
                    "toggle_file_tree_mode",
                    if self.tree_view { "icons/list_tree.svg" } else { "icons/list_groups.svg" },
                    if self.tree_view {
                        if self.compact_empty_dirs {
                            "当前：树形目录（压缩空目录平展）· 点击切换平铺列表"
                        } else {
                            "当前：树形目录 · 点击切换平铺列表"
                        }
                    } else {
                        "当前：平铺列表 · 点击切换树形目录"
                    },
                    self.tree_view,
                    theme,
                    cx,
                    |this, _, _, cx| this.toggle_tree_view(cx),
                ));
            if self.tree_view {
                search_row = search_row.child(design::icon_toolbar_btn(
                    "toggle_expand_collapse_dirs",
                    if any_dir_collapsed { "icons/chevron_down.svg" } else { "icons/chevron_up.svg" },
                    if any_dir_collapsed { "展开全部目录" } else { "折叠全部目录" },
                    false,
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        if any_dir_collapsed {
                            this.expand_all_dirs(cx);
                        } else {
                            this.collapse_all_dirs(cx);
                        }
                    },
                ));
            }
            search_row = search_row.child(design::icon_toolbar_btn(
                "quick_only_unreviewed",
                if self.only_unreviewed { "icons/eye_off.svg" } else { "icons/eye.svg" },
                if self.only_unreviewed { "当前仅看未审（点击显示全部）" } else { "仅显示未审阅文件" },
                self.only_unreviewed,
                theme,
                cx,
                |this, _, _, cx| {
                    this.only_unreviewed = !this.only_unreviewed;
                    this.sync_filter(cx);
                },
            ));

            if !query_lower.is_empty() {
                search_row = search_row.child(design::compact_action("review_clear",None,"清除",false,false,false,None,
                    theme,cx,|this,_,_,cx| {
                        this.filter_input.update(cx,|i,cx|i.set_text(String::new(),cx));
                        this.sync_filter(cx);
                    }));
            }
            left_panel = left_panel.child(search_row);

            // Quiet borderless review progress strip (reviewed + staged counts).
            if self.bundle.is_some() {
                let files = self.repo_files(repo_id).collect::<Vec<_>>();
                let total=files.len();
                let done=files.iter().filter(|f|f.reviewed).count();
                let staged_total=files.iter().filter(|f|f.staged).count();
                let pct = if total == 0 {
                    0.0
                } else {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                };
                let fill_w = px((review_tree_w - 20.0).max(20.0) * pct);
                left_panel = left_panel.child(
                    div()
                        .px_2()
                        .pb_2()
                        .border_b_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(theme.ui_text(11.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .text_color(theme.colors.foreground.secondary)
                                                .child(format!("已处理 {}/{}", done, total)),
                                        )
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(10.5))
                                                .text_color(if pct >= 0.999 {
                                                    theme.colors.status.success.foreground
                                                } else {
                                                    theme.colors.accent.foreground
                                                })
                                                .child(format!("{:.0}%", pct * 100.0)),
                                        )
                                        .when(staged_total > 0, |d| {
                                            d.child(
                                                div()
                                                    .px(px(4.5))
                                                    .rounded(px(4.0))
                                                    .bg(theme.colors.status.success.background)
                                                    .text_size(theme.ui_text(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.colors.status.success.foreground)
                                                    .child(format!("已暂 {staged_total}")),
                                            )
                                        }),
                                )
                                .child(design::diff_delta_text(
                                    files.iter().map(|f| f.insertions).sum(),
                                    files.iter().map(|f| f.deletions).sum(),
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.0))
                                .rounded(px(999.0))
                                .bg(theme.colors.surface.panel)
                                .child(
                                    div()
                                        .h_full()
                                        .w(fill_w)
                                        .rounded(px(999.0))
                                        .bg(design::progress_gradient(theme)),
                                ),
                        ),
                );
            }

            // Flat children let GPUI reveal the exact row, including nested files.
            let reveal = std::mem::take(&mut self.reveal_selection);
            for &lane in self.lanes() {
            let mut row_index=0usize;
            let sections = self.grouped_sections(&query_lower,lane);
            let count:usize=sections.iter().map(|(_,v)| v.len()).sum();
            left_panel=left_panel.child(div().flex_shrink_0().px_2().py_1().border_t_1()
                .border_color(theme.colors.stroke.subtle).bg(theme.colors.surface.chrome)
                .text_size(theme.ui_text(11.5)).font_weight(FontWeight::MEDIUM)
                .child(format!("{}  {count}",lane.title())));
            let mut left_scroll = div()
                .id(SharedString::from(format!("gitspace_review_list_{lane:?}_{}",self.tree_snapshot.is_some())))
                .track_scroll(&self.lane_scroll[lane as usize])
                .when(count>0 || self.bundle.is_none(),|d|d.flex_1())
                .when(count==0 && self.bundle.is_some(),|d| d.h(px(30.0)).child(
                    div().pl_1().text_color(theme.colors.foreground.secondary).child(
                        if self.tree_snapshot.is_some() { "没有匹配文件" } else { "暂无文件" })))
                .min_h_0()
                .overflow_y_scroll()
                .px_1()
                .py_1()
                .flex()
                .flex_col()
                .gap(px(1.5));

            if self.bundle.is_some() {
                for (g_idx, (group_label, files)) in sections.into_iter().enumerate() {
                    row_index+=1;
                    let g_idx = format!("{lane:?}_{g_idx}");
                    let section_key = lane.section(&group_label);
                    let collapsed = self.collapsed_groups.contains(&section_key);
                    let chevron = if collapsed {
                        "icons/chevron_right.svg"
                    } else {
                        "icons/chevron_down.svg"
                    };
                    let gk = section_key.clone();
                    let rail_color = files
                        .first()
                        .map(|f| design::bucket_accent(f.bucket, theme))
                        .unwrap_or(theme.colors.accent.solid);
                    left_scroll = left_scroll.child(
                        div()
                            .id(SharedString::from(format!("grp_hdr_{g_idx}")))
                            .flex_shrink_0()
                            .w_full()
                            .px_2()
                            .py(px(4.0))
                            .mt_1()
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.collapsed_groups.remove(&gk) {
                                    this.collapsed_groups.insert(gk.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(svg_icon(chevron, theme.colors.foreground.secondary, px(11.0)))
                                    .child(design::status_dot(rail_color, 6.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(group_label),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("{}", files.len())),
                            ),
                    );

                    if !collapsed {
                        if self.tree_view {
                            let tree_rows = build_section_tree_rows(
                                &section_key,
                                &files,
                                self.compact_empty_dirs,
                                &self.collapsed_dirs,
                            );
                            let guide_color = theme
                                .colors
                                .stroke
                                .subtle
                                .opacity(if theme.is_dark { 0.24 } else { 0.30 });
                            let selected_guide_color = theme
                                .colors
                                .stroke
                                .subtle
                                .opacity(if theme.is_dark { 0.14 } else { 0.16 });
                            for (r_idx, trow) in tree_rows.into_iter().enumerate() {
                                match trow {
                                    FileTreeRow::Dir {
                                        collapse_key,
                                        display_label,
                                        full_rel_path,
                                        abs_dir_path,
                                        depth,
                                        collapsed: dir_collapsed,
                                        file_count,
                                        reviewed_count,
                                        descendant_keys,
                                        ..
                                    } => {
                                        let mut guides = div()
                                            .flex()
                                            .items_stretch()
                                            .flex_shrink_0()
                                            .h_full();
                                        for _ in 0..depth.min(7) {
                                            guides = guides.child(
                                                div()
                                                    .w(px(12.0))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .justify_center()
                                                    .child(
                                                        div()
                                                            .w(px(1.0))
                                                            .h_full()
                                                            .bg(guide_color),
                                                    ),
                                            );
                                        }
                                        let ck_click = collapse_key.clone();
                                        let ck_ctx = collapse_key;
                                        let full_rel_ctx = full_rel_path.clone();
                                        let full_rel_tip = full_rel_path;
                                        let all_rev = file_count > 0 && reviewed_count == file_count;
                                        let folder_icon = "icons/folder.svg";
                                        let dir_chev = if dir_collapsed {
                                            "icons/chevron_right.svg"
                                        } else {
                                            "icons/chevron_down.svg"
                                        };
                                        let dir_row = div()
                                            .id(SharedString::from(format!("tdir_{g_idx}_{r_idx}")))
                                            .relative()
                                            .w_full()
                                            .h(px(25.0))
                                            .pl(px(8.0))
                                            .pr(px(6.0))
                                            .rounded(px(4.0))
                                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gitcomet_tooltip(theme, full_rel_tip.into())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.collapsed_dirs.remove(&ck_click) {
                                                    this.collapsed_dirs.insert(ck_click.clone());
                                                }
                                                cx.notify();
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_dir_context_menu(lane,
                                                        ck_ctx.clone(),
                                                        full_rel_ctx.clone(),
                                                        abs_dir_path.clone(),
                                                        dir_collapsed,
                                                        all_rev,
                                                        descendant_keys.clone(),
                                                        e.position,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(guides)
                                            .child(
                                                div()
                                                    .w(px(12.0))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(svg_icon(
                                                        dir_chev,
                                                        theme.colors.foreground.secondary,
                                                        px(10.0),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .ml(px(3.0))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .child(svg_icon(
                                                        folder_icon,
                                                        if dir_collapsed {
                                                            theme.colors.foreground.secondary
                                                        } else {
                                                            theme.colors.accent.foreground.opacity(0.85)
                                                        },
                                                        px(13.0),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .ml(px(5.0))
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(theme.ui_text(11.5))
                                                    .when(depth == 0, |d| d.font_weight(FontWeight::MEDIUM))
                                                    .text_color(if all_rev {
                                                        theme.colors.foreground.secondary
                                                    } else {
                                                        theme.colors.foreground.primary
                                                    })
                                                    .child(matched_text(display_label.to_string(), &query_lower,theme)),
                                            )
                                            .child(
                                                div()
                                                    .ml(px(4.0))
                                                    .flex_shrink_0()
                                                    .text_size(theme.ui_text(10.0))
                                                    .text_color(if all_rev {
                                                        theme.colors.status.success.foreground
                                                    } else {
                                                        theme.colors.foreground.secondary
                                                    })
                                                    .child(if all_rev {
                                                        format!("✓{file_count}")
                                                    } else {
                                                        format!("{file_count}")
                                                    }),
                                            );
                                        left_scroll = left_scroll.child(dir_row.flex_shrink_0());
                                        row_index+=1;
                                    }
                                    FileTreeRow::File {
                                        depth,
                                        file_name,
                                        item: file,
                                    } => {
                                        let is_selected = self.selected_lane == lane && self.selected_key.as_ref()
                                            == Some(&(file.repo_id.clone(), file.rel_path.clone()));
                                        let status_letter = match file.status_code.as_str() {
                                            "?" | "A" => "A",
                                            "D" => "D",
                                            "R" => "R",
                                            _ => "M",
                                        };
                                        let st_colors = design::git_status_colors(&file.status_code, theme);
                                        let f_icon = file_icon_for_path(Path::new(&file.rel_path));
                                        let file_open = file.clone();
                                        let file_rev = file.clone();
                                        let file_ctx = file.clone();
                                        let editor_ctx = self.resolve_editor_for_file(&file.repo_id, cx);
                                        let tip: SharedString =
                                            format!("[{}] {}", file.repo_id, file.rel_path).into();

                                        let row_bg = if is_selected {
                                            theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                                        } else if file.staged && highlight_staged {
                                            theme.colors.status.success.background.opacity(if theme.is_dark { 0.24 } else { 0.34 })
                                        } else {
                                            theme.colors.surface.canvas.opacity(0.0)
                                        };
                                        let row_guide_color = if is_selected {
                                            selected_guide_color
                                        } else {
                                            guide_color
                                        };

                                        let mut guides = div()
                                            .flex()
                                            .items_stretch()
                                            .flex_shrink_0()
                                            .h_full();
                                        for _ in 0..depth.min(7) {
                                            guides = guides.child(
                                                div()
                                                    .w(px(12.0))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .justify_center()
                                                    .child(
                                                        div()
                                                            .w(px(1.0))
                                                            .h_full()
                                                            .bg(row_guide_color),
                                                    ),
                                            );
                                        }

                                        let row = div()
                                            .id(SharedString::from(format!("tfile_{g_idx}_{r_idx}")))
                                            .relative()
                                            .w_full()
                                            .h(px(25.0))
                                            .pl(px(8.0))
                                            .pr(px(6.0))
                                            .rounded(px(4.0))
                                            .bg(row_bg)
                                            .hover_style(move |s| {
                                                if is_selected {
                                                    s
                                                } else {
                                                    s.bg(theme.hover_overlay())
                                                }
                                            })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gitcomet_tooltip(theme, tip)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_lane_file(lane,&file_open, cx);
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_file_context_menu(lane,
                                                        file_ctx.clone(),
                                                        e.position,
                                                        editor_ctx.clone(),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .when(is_selected || (file.staged && highlight_staged), |d| {
                                                d.child(
                                                    div()
                                                        .absolute()
                                                        .left(px(1.5))
                                                        .top(px(4.5))
                                                        .bottom(px(4.5))
                                                        .w(px(2.5))
                                                        .rounded(px(999.0))
                                                        .bg(if is_selected {
                                                            theme.colors.accent.solid
                                                        } else {
                                                            theme.colors.status.success.foreground.opacity(0.78)
                                                        }),
                                                )
                                            })
                                            .child(guides)
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("tfchk_{g_idx}_{r_idx}")))
                                                    .ml(px(1.0))
                                                    .w(px(26.0))
                                                    .h(px(15.0))
                                                    .flex_shrink_0()
                                                    .rounded(px(4.0))
                                                    .hover_style(move |s| s.bg(theme.hover_overlay()))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.toggle_file_reviewed(lane,&file_rev, cx);
                                                    }))
                                                    .child(review_marker(self.file_status(&file), theme)),
                                            )
                                            .child(
                                                div()
                                                    .ml(px(4.0))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .child(svg_icon(
                                                        f_icon,
                                                        if is_selected {
                                                            theme.colors.foreground.emphasis
                                                        } else {
                                                            theme.colors.foreground.secondary
                                                        },
                                                        px(13.5),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .ml(px(5.0))
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(theme.ui_text(12.0))
                                                    .when(is_selected, |d| d.font_weight(FontWeight::MEDIUM))
                                                    .text_color(if file.reviewed && !is_selected {
                                                        theme.colors.foreground.secondary
                                                    } else if is_selected {
                                                        theme.colors.foreground.emphasis
                                                    } else {
                                                        theme.colors.foreground.primary
                                                    })
                                                    .child(matched_text(file_name.to_string(), &query_lower,theme)),
                                            )
                                            .child(
                                                div()
                                                    .ml(px(4.0))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(3.5))
                                                    .when(file.open_annotations > 0, |d| {
                                                        d.child(
                                                            div()
                                                                .px(px(4.0))
                                                                .rounded(px(999.0))
                                                                .bg(theme.colors.status.info.background)
                                                                .text_size(theme.ui_text(9.5))
                                                                .text_color(theme.colors.status.info.foreground)
                                                                .child(format!("{}", file.open_annotations)),
                                                        )
                                                    })
                                                    .child(design::diff_delta_text(
                                                        file.insertions,
                                                        file.deletions,
                                                        theme,
                                                    ))
                                                    .when(file.staged && highlight_staged, |d| {
                                                        let badge_txt = if file.unstaged { "部暂" } else { "已暂" };
                                                        d.child(
                                                            div()
                                                                .px(px(4.0))
                                                                .py(px(0.5))
                                                                .rounded(px(3.5))
                                                                .bg(theme.colors.status.success.background)
                                                                .border_1()
                                                                .border_color(theme.colors.status.success.foreground.opacity(0.32))
                                                                .text_size(theme.ui_text(9.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(theme.colors.status.success.foreground)
                                                                .child(badge_txt),
                                                        )
                                                    })
                                                    .when(file.staged && !highlight_staged, |d| {
                                                        d.child(design::status_dot(
                                                            theme.colors.status.success.foreground,
                                                            5.0,
                                                        ))
                                                    })
                                                    .child(
                                                        div()
                                                            .text_size(theme.ui_text(10.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(st_colors.foreground)
                                                            .child(status_letter),
                                                    ),
                                            );

                                        if reveal && is_selected { self.lane_scroll[lane as usize].scroll_to_item(row_index); }
                                        row_index+=1;
                                        left_scroll = left_scroll.child(row.flex_shrink_0());
                                    }
                                }
                            }
                        } else {
                            for (f_idx, file) in files.into_iter().enumerate() {
                                let is_selected = self.selected_lane == lane && self.selected_key.as_ref()
                                    == Some(&(file.repo_id.clone(), file.rel_path.clone()));
                                let (parent_dir, file_name) = split_parent_and_name(&file.rel_path);
                                let status_letter = match file.status_code.as_str() {
                                    "?" | "A" => "A",
                                    "D" => "D",
                                    "R" => "R",
                                    _ => "M",
                                };
                                let st_colors = design::git_status_colors(&file.status_code, theme);
                                let f_icon = file_icon_for_path(Path::new(&file.rel_path));
                                let file_open = file.clone();
                                let file_rev = file.clone();
                                let file_ctx = file.clone();
                                let editor_ctx = self.resolve_editor_for_file(&file.repo_id, cx);

                                let ann_txt = if file.open_annotations > 0 {
                                    format!(" · {} 批注", file.open_annotations)
                                } else {
                                    String::new()
                                };

                                let row_bg = if is_selected {
                                    theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                                } else if file.staged && highlight_staged {
                                    theme.colors.status.success.background.opacity(if theme.is_dark { 0.24 } else { 0.34 })
                                } else {
                                    theme.colors.surface.canvas.opacity(0.0)
                                };

                                let row = div()
                                    .id(SharedString::from(format!("frow_{g_idx}_{f_idx}")))
                                    .w_full()
                                    .px(px(6.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(row_bg)
                                    .hover_style(move |s| {
                                        if is_selected {
                                            s
                                        } else {
                                            s.bg(theme.hover_overlay())
                                        }
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_lane_file(lane,&file_open, cx);
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_file_context_menu(lane,
                                                file_ctx.clone(),
                                                e.position,
                                                editor_ctx.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(2.5))
                                            .h(px(24.0))
                                            .flex_shrink_0()
                                            .rounded(px(999.0))
                                            .bg(if is_selected {
                                                theme.colors.accent.solid
                                            } else if file.staged && highlight_staged {
                                                theme.colors.status.success.foreground.opacity(0.78)
                                            } else {
                                                theme.colors.surface.canvas.opacity(0.0)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("fchk_{g_idx}_{f_idx}")))
                                            .w(px(26.0))
                                            .h(px(16.0))
                                            .flex_shrink_0()
                                            .rounded(px(4.0))
                                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_file_reviewed(lane,&file_rev, cx);
                                            }))
                                            .child(review_marker(self.file_status(&file), theme)),
                                    )
                                    .child(svg_icon(
                                        f_icon,
                                        if is_selected {
                                            theme.colors.foreground.emphasis
                                        } else {
                                            theme.colors.foreground.secondary
                                        },
                                        px(14.0),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.5))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .text_size(theme.ui_text(12.0))
                                                            .when(is_selected, |d| d.font_weight(FontWeight::MEDIUM))
                                                            .text_color(if file.reviewed && !is_selected {
                                                                theme.colors.foreground.secondary
                                                            } else if is_selected {
                                                                theme.colors.foreground.emphasis
                                                            } else {
                                                                theme.colors.foreground.primary
                                                            })
                                                            .child(matched_text(file_name.to_string(), &query_lower,theme)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(4.0))
                                                            .child(design::diff_delta_text(
                                                                file.insertions,
                                                                file.deletions,
                                                                theme,
                                                            ))
                                                            .when(file.staged && highlight_staged, |d| {
                                                                let badge_txt = if file.unstaged { "部暂" } else { "已暂" };
                                                                d.child(
                                                                    div()
                                                                        .px(px(4.0))
                                                                        .py(px(0.5))
                                                                        .rounded(px(3.5))
                                                                        .bg(theme.colors.status.success.background)
                                                                        .border_1()
                                                                        .border_color(theme.colors.status.success.foreground.opacity(0.32))
                                                                        .text_size(theme.ui_text(9.0))
                                                                        .font_weight(FontWeight::SEMIBOLD)
                                                                        .text_color(theme.colors.status.success.foreground)
                                                                        .child(badge_txt),
                                                                )
                                                            })
                                                            .when(file.staged && !highlight_staged, |d| {
                                                                d.child(design::status_dot(
                                                                    theme.colors.status.success.foreground,
                                                                    5.0,
                                                                ))
                                                            })
                                                            .child(
                                                                div()
                                                                    .text_size(theme.ui_text(10.0))
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .text_color(st_colors.foreground)
                                                                    .child(status_letter),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(theme.ui_text(10.5))
                                                    .text_color(theme.colors.foreground.secondary)
                                                    .child(format!("[{}] {}{ann_txt}", file.repo_id, parent_dir)),
                                            ),
                                    );

                                if reveal && is_selected { self.lane_scroll[lane as usize].scroll_to_item(row_index); }
                                row_index+=1;
                                left_scroll = left_scroll.child(row.flex_shrink_0());
                            }
                        }
                    }
                }
            } else if let Some(ref banner) = self.status_banner {
                left_scroll = left_scroll.child(
                    div()
                        .p_3()
                        .text_size(theme.ui_text(11.5))
                        .text_color(theme.colors.foreground.secondary)
                        .child(banner.clone()),
                );
            }

            left_panel = left_panel.child(left_scroll);
            }

            // Clean Fork-style collapsible Human Commit Footer (zero button crowding when collapsed).
            let cur_repo_label = self
                .commit_target.as_ref()
                .map(|target| target.repo_id.clone())
                .unwrap_or_else(|| "-".to_string());
            let (staged_n, total_n) = self.staged_count_for_repo(&cur_repo_label);
            let mut commit_box = div()
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.chrome)
                .flex()
                .flex_col();

            commit_box = commit_box.child(
                div()
                    .w_full()
                    .h(px(34.0))
                    .px_2()
                    .flex()
                    .gap_1()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("toggle_commit_drawer_row")
                            .h_full()
                            .flex_shrink_0()
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_commit_drawer = !this.show_commit_drawer;
                                cx.notify();
                            }))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(svg_icon(
                                if self.show_commit_drawer {
                                    "icons/chevron_down.svg"
                                } else {
                                    "icons/chevron_right.svg"
                                },
                                theme.colors.foreground.secondary,
                                px(12.0),
                            ))
                            .child(svg_icon(
                                "icons/git_commit.svg",
                                theme.colors.accent.foreground,
                                px(13.0),
                            ))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(theme.ui_text(12.0))
                                    .text_color(theme.colors.foreground.primary)
                                    .child("提交"),
                            ),
                    )
                    .child(design::dropdown_trigger_sized(
                        "review_commit_repo_picker", None, cur_repo_label.clone(), None, false,
                        158.0, format!("切换提交仓库 · {cur_repo_label}"), theme, cx,
                        |this, _, bounds, _, cx| this.open_commit_repo_menu(bounds, cx),
                    ))
                    .child(design::semantic_pill(
                        format!("暂存 {staged_n}/{total_n}"),
                        if staged_n > 0 {
                            theme.colors.status.success
                        } else {
                            theme.colors.status.info
                        },
                        theme,
                    )),
            );

            if self.show_commit_drawer && self.commit_target.is_some() {
                let mut drawer = div()
                    .px_2()
                    .pb_2()
                    .pt_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0));

                // Stage all / unstage all + conventional prefix chips inside drawer.
                let mut chip_row = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_1();
                let mut prefixes = div().flex().flex_wrap().items_center().gap(px(3.0));
                for (p_idx, (lbl, pfx)) in [
                    ("feat", format!("feat({cur_repo_label}): ")),
                    ("fix", format!("fix({cur_repo_label}): ")),
                    ("refactor", "refactor: ".to_string()),
                ]
                .into_iter()
                .enumerate()
                {
                    prefixes = prefixes.child(design::compact_action(
                        format!("pfx_{p_idx}"),
                        None,
                        lbl,
                        false,
                        false,
                        false,
                        Some(format!("填入前缀 {pfx}").into()),
                        theme,
                        cx,
                        move |this, _, _, cx| {
                            this.commit_msg_input.update(cx, |inp, cx| {
                                let cur = inp.text().to_string();
                                if !cur.starts_with(&pfx) {
                                    inp.set_text(format!("{pfx}{cur}"), cx);
                                }
                            });
                        },
                    ));
                }
                prefixes = prefixes.child(design::compact_action(
                    "ai_draft_commit_btn",
                    None,
                    "AI 生成",
                    false,
                    true,
                    false,
                    Some(format!("按配置模板（{commit_preset_label}）生成提交说明").into()),
                    theme,
                    cx,
                    |this, _, _, cx| this.fill_ai_commit_draft(cx),
                ));
                chip_row = chip_row.child(prefixes).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(design::icon_toolbar_btn(
                            "readiness_check_btn",
                            "icons/shield_alert.svg",
                            "提交前就绪度体检",
                            self.show_readiness_drawer,
                            theme,
                            cx,
                            |this, _, _, cx| this.run_readiness_check(cx),
                        ))
                        .child(design::icon_toolbar_btn(
                            "stage_all_btn",
                            "icons/plus.svg",
                            format!("全部暂存 ({cur_repo_label})"),
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| this.stage_or_unstage_all_async(false, cx),
                        ))
                        .child(design::icon_toolbar_btn(
                            "unstage_all_btn",
                            "icons/minus.svg",
                            format!("全部取消暂存 ({cur_repo_label})"),
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| this.stage_or_unstage_all_async(true, cx),
                        )),
                );

                // TextInput grows with visual lines and owns the caret-aware scroll viewport.
                let commit_input_wrap = div().w_full().flex_shrink_0().child(self.commit_msg_input.clone());
                drawer = drawer
                    .child(chip_row)
                    .child(commit_input_wrap)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(theme.ui_text(10.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!("格式：{commit_preset_label}"))
                            .child(
                                div()
                                    .id("open_commit_fmt_settings")
                                    .cursor_pointer()
                                    .text_color(theme.colors.accent.foreground)
                                    .hover_style(move |s| s.underline())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Ok(cid) = extension_id().contribution(SETTINGS_REVIEW_PAGE) {
                                            let _ = this.context.window.open_settings_at(
                                                SettingsTarget::Extension(cid),
                                                cx,
                                            );
                                        }
                                    }))
                                    .child("配置模板 →"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(design::compact_action(
                                "toggle_amend",
                                None,
                                if self.commit_amend { "追加提交 ✓" } else { "追加提交" },
                                false,
                                self.commit_amend,
                                false,
                                Some("追加修改上一次提交".into()),
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.commit_amend = !this.commit_amend;
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                "exec_commit_btn",
                                Some("icons/git_commit.svg"),
                                "提交",
                                true,
                                false,
                                false,
                                Some(format!("提交到 {cur_repo_label}").into()),
                                theme,
                                cx,
                                |this, _, _, cx| this.run_manual_commit(cx),
                            )),
                    );

                commit_box = commit_box.child(design::compact_action(
                    "commit_to_pick", None, "优选到推送分支", false, self.pick_panel.is_some(), false,
                    Some("仅列出已经提交的变更，按仓库确认".into()), theme, cx,
                    |this, _, _, cx| this.toggle_picks(cx),
                ));

                if !self.recent_messages.is_empty() {
                    let mut rec_box = div()
                        .pt_1()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .text_size(theme.ui_text(10.5))
                        .text_color(theme.colors.foreground.secondary);
                    for (r_idx, m) in self.recent_messages.iter().take(3).enumerate() {
                        let subject = m.lines().next().unwrap_or_default();
                        let m_fill = if self.commit_msg_multiline { m.clone() } else { subject.to_owned() };
                        let short: String = subject.chars().take(34).collect();
                        rec_box = rec_box.child(
                            div()
                                .id(SharedString::from(format!("rec_msg_{r_idx}")))
                                .px_1()
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .hover_style(move |s| s.bg(theme.hover_overlay()))
                                .cursor_pointer()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let txt = m_fill.clone();
                                    this.commit_msg_input.update(cx, |inp, cx| inp.set_text(txt, cx));
                                }))
                                .child(format!("↺ {short}")),
                        );
                    }
                    drawer = drawer.child(rec_box);
                }

                commit_box = commit_box.child(design::smooth_enter("commit_drawer_in", drawer));
            }
            left_panel = left_panel.child(commit_box);
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == ReviewSplitKey::FileTree);
            main_split = main_split.child(left_panel).child(design::vertical_resize_splitter(
                "gs_review_tree_splitter",
                ReviewSplitKey::FileTree,
                200.0,
                560.0,
                300.0,
                dragging,
                theme,
                cx,
                |this, cx| this.state_entity.read(cx).settings.layout.review_tree_width,
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.review_tree_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.review_tree_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let total_files = self.bundle.as_ref().map(|b| b.total_files);
            main_split = main_split.child(design::collapsed_pane_rail(
                "gs_review_expand_tree_rail",
                "icons/list_tree.svg",
                "展开改动文件树",
                total_files,
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_file_list = true;
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.review_tree_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    cx.notify();
                },
            ));
        }

        // 3. Right pane: Optional drawers + 1 ultra-slim contextual file ribbon + native DiffPane.
        let mut right_col = div().flex_1().min_w_0().h_full().flex().flex_col();

        // Requirement Associated Documents Drawer (discovered artifacts, migrations, reports, docs).
        if self.show_docs_drawer && req_docs_enabled {
            let doc_count = self.req_docs.len();
            let selected_doc = self.selected_doc_path.clone();
            let editor_for_docs = external_editor.clone();
            let mut doc_list = div()
                .id("review_req_docs_list")
                .w(px(260.0))
                .flex_shrink_0()
                .h_full()
                .overflow_y_scroll()
                .border_r_1()
                .border_color(theme.colors.stroke.subtle)
                .p_1()
                .flex()
                .flex_col()
                .gap(px(2.0));
            if self.req_docs.is_empty() {
                doc_list = doc_list.child(
                    div()
                        .p_2()
                        .text_size(theme.ui_text(11.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("未发现关联文档，可在「需求与工作树」调整检索目录。"),
                );
            } else {
                for (d_idx, doc) in self.req_docs.iter().enumerate() {
                    let is_sel = selected_doc.as_ref() == Some(&doc.abs_path);
                    let path_click = doc.abs_path.clone();
                    let cat_colors = match doc.category {
                        gitspace_workspace::RequirementDocCategory::DatabaseMigration => theme.colors.status.warning,
                        gitspace_workspace::RequirementDocCategory::TestReport => theme.colors.status.success,
                        gitspace_workspace::RequirementDocCategory::CodeChange => theme.colors.status.info,
                        _ => theme.colors.status.info,
                    };
                    doc_list = doc_list.child(
                        div()
                            .id(SharedString::from(format!("rev_doc_item_{d_idx}")))
                            .w_full()
                            .px_2()
                            .py(px(4.5))
                            .rounded(px(5.0))
                            .bg(if is_sel {
                                theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                            } else {
                                theme.colors.surface.raised.opacity(0.0)
                            })
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_req_doc_preview(path_click.clone(), cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(theme.ui_text(11.5))
                                            .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                            .text_color(theme.colors.foreground.primary)
                                            .child(doc.name.clone()),
                                    )
                                    .child(design::semantic_pill(
                                        doc.category.label_zh(),
                                        cat_colors,
                                        theme,
                                    )),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(theme.ui_text(10.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(doc.rel_path.clone()),
                            ),
                    );
                }
            }

            let preview_text = self
                .selected_doc_preview
                .clone()
                .unwrap_or_else(|| "点击左侧文档项预览内容…".to_string());
            let mut preview_hdr = div()
                .h(px(28.0))
                .px_2()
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
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground.primary)
                        .child(
                            selected_doc
                                .as_ref()
                                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                                .unwrap_or_else(|| "文档预览".to_string()),
                        ),
                );
            if let Some(sel_path) = selected_doc {
                let p_edit = sel_path.clone();
                let p_finder = sel_path;
                let ed_name = editor_for_docs.clone();
                preview_hdr = preview_hdr.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(design::compact_action(
                            "rev_doc_open_editor",
                            Some("icons/external_link.svg"),
                            "编辑",
                            false,
                            false,
                            false,
                            Some(format!("用 {} 打开文档", app_display_name(&ed_name)).into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                let _ = open_in_external_app(&ed_name, &p_edit);
                                let _ = this.context.window.notify("已在编辑器中打开需求文档", cx);
                            },
                        ))
                        .child(design::compact_action(
                            "rev_doc_reveal_finder",
                            Some("icons/folder.svg"),
                            "访达",
                            false,
                            false,
                            false,
                            Some("在访达中显示此文档".into()),
                            theme,
                            cx,
                            move |_, _, _, _| {
                                let _ = std::process::Command::new("open").arg("-R").arg(&p_finder).spawn();
                            },
                        )),
                );
            }

            let docs_panel = div()
                .w_full()
                .h(px(230.0))
                .flex_shrink_0()
                .border_b_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.raised)
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(30.0))
                        .px_3()
                        .border_b_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(theme.ui_text(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(svg_icon("icons/file.svg", theme.colors.accent.foreground, px(13.0)))
                                .child(format!("需求关联文档 ({doc_count})")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(design::compact_action(
                                    "rev_docs_cfg_link",
                                    Some("icons/cog.svg"),
                                    "配置规则",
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
                                ))
                                .child(design::icon_toolbar_btn(
                                    "close_req_docs_drawer",
                                    "icons/generic_close.svg",
                                    "收起需求文档面板",
                                    false,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.show_docs_drawer = false;
                                        cx.notify();
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .child(doc_list)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .flex()
                                .flex_col()
                                .child(preview_hdr)
                                .child(
                                    div()
                                        .id("review_req_doc_preview_scroll")
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .p_2()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.primary)
                                        .child(preview_text),
                                ),
                        ),
                );
            right_col = right_col.child(design::smooth_enter("rev_docs_drawer_in", docs_panel));
        }

        // Requirement Context Drawer (spec, active constraints, plan steps, bound worktrees + local app picker).
        if self.show_praxis_drawer {
            if let Some(ref bundle) = self.bundle {
                if let Some(ref praxis) = bundle.praxis {
                    let bound_wts: Vec<(String, String, String, PathBuf, Option<String>)> = self
                        .state_entity
                        .read(cx)
                        .workspace_for_path(&workdir)
                        .and_then(|ws| ws.overview.active_tasks.iter().find(|t| t.req_id == bundle.req_id))
                        .map(|t| {
                            t.repos
                                .iter()
                                .map(|r| {
                                    (
                                        r.repo_id.clone(),
                                        r.repo_name.clone(),
                                        r.repo_kind.clone(),
                                        r.worktree_path.clone(),
                                        r.base_revision.as_ref().map(|s| s.chars().take(8).collect()),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    let mut hdr_left = div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(format!("需求详情 · {} {}", praxis.requirement_id, bundle.title)),
                        )
                        .child(design::semantic_pill(
                            praxis.status_label_zh.clone(),
                            theme.colors.status.info,
                            theme,
                        ));
                    if let Some(ref acc) = praxis.acceptance_label_zh {
                        hdr_left = hdr_left.child(design::semantic_pill(
                            acc.clone(),
                            theme.colors.status.warning,
                            theme,
                        ));
                    }
                    for dom in praxis.domains.iter().take(4) {
                        hdr_left = hdr_left.child(design::semantic_pill(
                            dom.clone(),
                            theme.colors.status.success,
                            theme,
                        ));
                    }

                    let mut pbox = div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.colors.stroke.subtle)
                        .bg(theme.colors.surface.raised)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .text_size(theme.ui_text(11.5))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(hdr_left)
                                .child(design::icon_toolbar_btn(
                                    "close_praxis_drawer",
                                    "icons/generic_close.svg",
                                    "收起需求上下文",
                                    false,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.show_praxis_drawer = false;
                                        cx.notify();
                                    },
                                )),
                        );

                    if !praxis.original_request.trim().is_empty() {
                        let req_short: String = praxis.original_request.trim().chars().take(240).collect();
                        pbox = pbox.child(
                            div()
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("原始需求：{req_short}")),
                        );
                    }

                    if !praxis.active_constraints.is_empty() {
                        let mut c_list = div()
                            .px_2()
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme.colors.status.warning.background.opacity(0.65))
                            .border_1()
                            .border_color(theme.colors.status.warning.border.opacity(0.45))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .text_color(theme.colors.status.warning.foreground);
                        for c in praxis.active_constraints.iter().take(4) {
                            c_list = c_list.child(format!("约束：{c}"));
                        }
                        pbox = pbox.child(c_list);
                    }

                    if !praxis.plan_steps.is_empty() {
                        let steps_preview = praxis
                            .plan_steps
                            .iter()
                            .take(4)
                            .enumerate()
                            .map(|(i, s)| format!("{}. {}", i + 1, s.chars().take(44).collect::<String>()))
                            .collect::<Vec<_>>()
                            .join("  ·  ");
                        pbox = pbox.child(
                            div()
                                .text_size(theme.ui_text(11.0))
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("实施计划：{steps_preview}")),
                        );
                    }

                    if !bound_wts.is_empty() {
                        let mut wt_row = div().flex().items_center().flex_wrap().gap(px(6.0));
                        for (w_idx, (rid, rname, rkind, wpath, base_short)) in bound_wts.into_iter().enumerate() {
                            let label = match base_short {
                                Some(b) => format!("{rname} ({rid} · 基准 {b})"),
                                None => format!("{rname} ({rid})"),
                            };
                            wt_row = wt_row.child(design::dropdown_trigger(
                                format!("praxis_wt_open_{w_idx}"),
                                Some("icons/open_external.svg"),
                                label,
                                None,
                                false,
                                "选择本机软件打开此关联工作树目录",
                                theme,
                                cx,
                                move |this, _, bounds, _, cx| {
                                    this.open_worktree_app_menu(
                                        wpath.clone(),
                                        rkind.clone(),
                                        bounds,
                                        cx,
                                    );
                                },
                            ));
                        }
                        pbox = pbox.child(wt_row);
                    }

                    right_col = right_col.child(design::smooth_enter("gs_praxis_drawer_in", pbox));
                }
            }
        }

        // Pre-commit Signoff Readiness Drawer.
        if self.show_readiness_drawer {
            if let Some(ref rd) = self.readiness_report {
                let status_colors = if rd.ready_to_commit {
                    theme.colors.status.success
                } else {
                    theme.colors.status.danger
                };
                let mut rd_box = div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .text_size(theme.ui_text(11.5))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(design::semantic_pill(
                                        if rd.ready_to_commit { "体检通过 · 可人工提交" } else { "存在阻断项 · 暂缓提交" },
                                        status_colors,
                                        theme,
                                    ))
                                    .child(
                                        div()
                                            .text_color(theme.colors.foreground.secondary)
                                            .child(format!(
                                                "{} 阻断 / {} 提醒 · {} 子仓",
                                                rd.blockers.len(),
                                                rd.warnings.len(),
                                                rd.repos.len()
                                            )),
                                    ),
                            )
                            .child(design::icon_toolbar_btn(
                                "close_readiness_drawer",
                                "icons/generic_close.svg",
                                "收起体检报告",
                                false,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.show_readiness_drawer = false;
                                    cx.notify();
                                },
                            )),
                    );
                for b in rd.blockers.iter().take(4) {
                    rd_box = rd_box.child(
                        div()
                            .text_color(theme.colors.status.danger.foreground)
                            .child(format!("• [阻断] {b}")),
                    );
                }
                for w in rd.warnings.iter().take(4) {
                    rd_box = rd_box.child(
                        div()
                            .text_color(theme.colors.status.warning.foreground)
                            .child(format!("• [提醒] {w}")),
                    );
                }
                right_col = right_col.child(design::smooth_enter("gs_readiness_in", rd_box));
            }
        }

        if self.show_risk_audit {
            if let Some(ref audit) = self.risk_audit {
                let mut rbar = div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .text_size(theme.ui_text(11.5))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "AI 风险体检 · {} 严重 / {} 警告 / {} 提示",
                                        audit.critical_count, audit.warning_count, audit.info_count
                                    )),
                            )
                            .child(design::icon_toolbar_btn(
                                "close_risk_bar",
                                "icons/generic_close.svg",
                                "收起风险体检",
                                false,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.show_risk_audit = false;
                                    cx.notify();
                                },
                            )),
                    );
                if audit.findings.is_empty() {
                    rbar = rbar.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("未发现高危静态风险项。"),
                    );
                } else {
                    let mut pills = div().flex().flex_wrap().gap(px(5.0));
                    for (rf_idx, f) in audit.findings.iter().take(12).enumerate() {
                        let rid = f.repo_id.clone();
                        let fp = f.file_path.clone();
                        let ln = f.line;
                        let short = f.file_path.rsplit('/').next().unwrap_or(&f.file_path);
                        let lbl = if f.file_path.is_empty() {
                            format!("{} {}", f.level.badge_zh(), f.title)
                        } else {
                            format!("{}:L{} {}", short, f.line, f.title)
                        };
                        let is_crit = f.level == gitspace_review::RiskLevel::Critical;
                        pills = pills.child(design::compact_action(
                            format!("rf_jump_{rf_idx}"),
                            None,
                            lbl,
                            false,
                            false,
                            is_crit,
                            Some("点击跳转到风险代码行".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                if !fp.is_empty() {
                                    this.jump_to_file_line(&rid, &fp, ln, cx);
                                }
                            },
                        ));
                    }
                    rbar = rbar.child(pills);
                }
                right_col = right_col.child(design::smooth_enter("gs_risk_strip_enter", rbar));
            }
        }

        if self.show_annotations_bar {
            let db_path = self.state_entity.read(cx).db_path.clone();
            let active_list: Vec<ReviewAnnotation> = self
                .task_annotations
                .iter()
                .filter(|a| a.status != AnnotationStatus::Resolved)
                .cloned()
                .collect();
            let mut abar = div()
                .w_full()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.raised)
                .flex()
                .flex_col()
                .gap(px(5.0))
                .text_size(theme.ui_text(11.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(format!("跨仓行间批注（{} 条未关闭）", active_list.len())),
                        )
                        .child(design::icon_toolbar_btn(
                            "close_ann_bar",
                            "icons/generic_close.svg",
                            "收起批注总览",
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                this.show_annotations_bar = false;
                                cx.notify();
                            },
                        )),
                );
            if active_list.is_empty() {
                abar = abar.child(
                    div()
                        .text_color(theme.colors.foreground.secondary)
                        .child("暂无未关闭批注。在右侧 Diff 点击任意行号槽或选中代码行即可写批注。"),
                );
            } else {
                for (a_idx, ann) in active_list.into_iter().take(8).enumerate() {
                    let rid = ann.repo_id.clone();
                    let fp = ann.file_path.clone();
                    let ln = ann.line_start;
                    let aid_res = ann.id.clone();
                    let aid_re = ann.id.clone();
                    let db_res = db_path.clone();
                    let db_re = db_path.clone();
                    let st_colors = match ann.status {
                        AnnotationStatus::Addressed => theme.colors.status.success,
                        _ => theme.colors.status.warning,
                    };
                    let st_tag = match ann.status {
                        AnnotationStatus::Addressed => "AI已改",
                        _ => "待改",
                    };
                    let note = ann
                        .addressed_note
                        .as_deref()
                        .map(|n| format!(" → AI: {n}"))
                        .unwrap_or_default();
                    abar = abar.child(
                        div()
                            .id(SharedString::from(format!("ann_item_{a_idx}")))
                            .px_2()
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.jump_to_file_line(&rid, &fp, ln, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(design::semantic_pill(st_tag, st_colors, theme))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(format!(
                                                "{}:L{} — {}{note}",
                                                ann.file_path.rsplit('/').next().unwrap_or(&ann.file_path),
                                                ann.line_start,
                                                ann.body
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(design::compact_action(
                                        format!("ar_{a_idx}"),
                                        Some("icons/check.svg"),
                                        "通过",
                                        false,
                                        true,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Ok(st) = ReviewStore::open(&db_res) {
                                                let _ = st.set_annotation_status(&aid_res, AnnotationStatus::Resolved);
                                            }
                                            GITSPACE_SIGNAL.bump();
                                            this.reload_bundle(cx);
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        format!("ao_{a_idx}"),
                                        "icons/undo.svg",
                                        "打回重改",
                                        false,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Ok(st) = ReviewStore::open(&db_re) {
                                                let _ = st.set_annotation_status(&aid_re, AnnotationStatus::Open);
                                            }
                                            GITSPACE_SIGNAL.bump();
                                            this.reload_bundle(cx);
                                        },
                                    )),
                            ),
                    );
                }
            }
            right_col = right_col.child(design::smooth_enter("gs_ann_strip_enter", abar));
        }

        // Ultra-slim 30px contextual metadata ribbon (NO duplicate filename, NO 7-button strip!).
        let _ = external_editor;
        if let Some(cur) = self.current_file().cloned() {
            let abs_path = Path::new(&cur.worktree_path).join(&cur.rel_path);
            let resolved_editor = self.resolve_editor_for_file(&cur.repo_id, cx);
            let editor_open = resolved_editor.clone();
            let editor_menu = resolved_editor;
            let cur_for_menu = cur.clone();
            let cur_for_discard = cur.clone();
            let is_discard_armed =
                self.armed_discard_key.as_ref() == Some(&(cur.repo_id.clone(), cur.rel_path.clone()));

            let mut left_meta = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(design::semantic_pill(
                    cur.repo_id.clone(),
                    theme.colors.status.info,
                    theme,
                ));

            if cur.staged {
                left_meta = left_meta.child(design::semantic_pill(
                    match (cur.unstaged, self.selected_lane) {
                        (true, Lane::Index) => "已暂存部分",
                        (true, Lane::Work) => "未暂存部分",
                        (true, Lane::Range) => "部分暂存",
                        _ => "已暂存",
                    },
                    theme.colors.status.success,
                    theme,
                ));
            }
            for reason in cur.risk_reasons.iter().take(2) {
                left_meta = left_meta.child(design::semantic_pill(
                    reason.clone(),
                    theme.colors.status.warning,
                    theme,
                ));
            }
            if !cur.symbols.is_empty() {
                left_meta = left_meta.child(design::dropdown_trigger(
                    "cur_symbols_picker",
                    Some("icons/code.svg"),
                    format!("符号 ({})", cur.symbols.len()),
                    None,
                    false,
                    "快速跳转到本次变更的函数/类定义",
                    theme,
                    cx,
                    |this, _, bounds, _, cx| this.open_symbols_menu(bounds, cx),
                ));
            }

            let mut right_meta = div().flex_shrink_0().flex().items_center().gap(px(4.0));
            if is_discard_armed {
                right_meta = right_meta
                    .child(design::compact_action(
                        "confirm_discard_btn",
                        Some("icons/undo.svg"),
                        "确认撤销改动",
                        false,
                        false,
                        true,
                        None,
                        theme,
                        cx,
                        move |this, _, _, cx| this.arm_or_discard_file(cur_for_discard.clone(), cx),
                    ))
                    .child(design::icon_toolbar_btn(
                        "cancel_discard_btn",
                        "icons/generic_close.svg",
                        "取消撤销",
                        false,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.armed_discard_key = None;
                            cx.notify();
                        },
                    ));
            }
            right_meta = right_meta
                .child(design::icon_toolbar_btn(
                    "act_open_ide",
                    "icons/open_external.svg",
                    format!("在 {editor_open} 中打开"),
                    false,
                    theme,
                    cx,
                    move |_, _, _, _| {
                        let _ = open_in_external_app(&editor_open, &abs_path);
                    },
                ))
                .child(design::icon_menu_btn(
                    "act_file_more",
                    "icons/more_vertical.svg",
                    "更多文件操作（全文 / 历史 / 访达 / 暂存 / 撤销）",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        this.open_file_context_menu(this.selected_lane,
                            cur_for_menu.clone(),
                            design::anchor_below(bounds),
                            editor_menu.clone(),
                            cx,
                        );
                    },
                ));

            let context_ribbon = div()
                .w_full()
                .h(px(30.0))
                .flex_shrink_0()
                .px_3()
                .border_b_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.canvas)
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(left_meta)
                .child(right_meta);

            right_col = right_col.child(context_ribbon);

            if self.show_file_history {
                let mut hist_bar = div()
                    .w_full()
                    .px_3()
                    .py(px(5.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(theme.ui_text(11.0));
                let mut chips = div().flex_1().flex().flex_wrap().items_center().gap(px(5.0));
                if self.file_history.is_empty() {
                    chips = chips.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("暂无历史提交（新文件）"),
                    );
                } else {
                    for (h_idx, h) in self.file_history.iter().take(6).enumerate() {
                        let oid = h.oid.clone();
                        let short = h.short_oid.clone();
                        let subj: String = h.subject.chars().take(20).collect();
                        chips = chips.child(design::compact_action(
                            format!("fh_{h_idx}"),
                            None,
                            format!("{} {} ({})", h.short_oid, subj, h.date),
                            false,
                            false,
                            false,
                            Some("点击打开此次提交的独立 Diff 窗口".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                this.open_history_commit_diff(oid.clone(), short.clone(), cx);
                            },
                        ));
                    }
                }
                hist_bar = hist_bar.child(chips).child(design::icon_toolbar_btn(
                    "close_file_hist",
                    "icons/generic_close.svg",
                    "收起文件历史",
                    false,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        this.show_file_history = false;
                        cx.notify();
                    },
                ));
                right_col = right_col.child(design::smooth_enter("file_hist_in", hist_bar));
            }
        }

        if let Some(pane) = &self.diff_pane {
            right_col = right_col.child(div().flex_1().min_h_0().size_full().child(pane.view()));

            // Selected-line commit attribution strip (author · time · short SHA · summary)
            let mut blame_strip = div()
                .id("review_selected_line_blame_bar")
                .w_full()
                .h(px(26.0))
                .flex_shrink_0()
                .px_3()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.raised)
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(theme.ui_text(11.5))
                .overflow_hidden();

            if let Some(range) = self.selected_range {
                let line_tag = if range.start == range.end {
                    format!("L{}", range.start)
                } else {
                    format!("L{}-L{}", range.start, range.end)
                };
                let side_tag = if range.side == DiffLineSide::Old { "旧版" } else { "新版" };
                blame_strip = blame_strip
                    .child(design::semantic_pill(line_tag, theme.colors.status.info, theme))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.ui_text(10.5))
                            .text_color(theme.colors.foreground.secondary)
                            .child(side_tag),
                    );
                if self.blame_loading {
                    blame_strip = blame_strip.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("正在读取选中行的提交人、提交时间与提交信息…"),
                    );
                } else if let Some(ref info) = self.selected_line_blame {
                    if info.uncommitted {
                        blame_strip = blame_strip
                            .child(design::semantic_pill("未提交改动", theme.colors.status.warning, theme))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child("该行属于当前工作树尚未提交的本地修改"),
                            );
                    } else {
                        let sha_full = info.commit_id.clone();
                        let sha_short = info.short_oid.clone();
                        blame_strip = blame_strip
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.primary)
                                    .child(info.author.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("{} · {}", info.relative_time, info.date)),
                            )
                            .child(
                                div()
                                    .id("review_blame_sha_copy")
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(theme.colors.surface.canvas)
                                    .border_1()
                                    .border_color(theme.colors.stroke.subtle)
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.accent.solid)
                                    .cursor_pointer()
                                    .hover_style(move |s| s.bg(theme.colors.interaction.hover_background))
                                    .child(sha_short)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(sha_full.clone()));
                                        let _ = this.context.window.notify(
                                            format!("已复制提交哈希：{}", &sha_full[..sha_full.len().min(10)]),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.colors.foreground.primary)
                                    .child(info.summary.clone()),
                            );
                    }
                } else {
                    blame_strip = blame_strip.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("未提交新文件或暂无该行提交归属"),
                    );
                }
            } else {
                blame_strip = blame_strip
                    .child(svg_icon("icons/git_commit.svg", theme.colors.foreground.disabled, px(12.0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.colors.foreground.secondary)
                            .child("点击代码行查看提交归属 · 点击行号槽添加批注"),
                    );
            }
            blame_strip = blame_strip.child(
                div()
                    .flex_shrink_0()
                    .text_size(theme.ui_text(10.5))
                    .text_color(theme.colors.foreground.secondary.opacity(0.8))
                    .child("快捷键：J/K 切文件 · V 已审 · S 暂存 · F 折叠 · B 追溯"),
            );
            right_col = right_col.child(blame_strip);
        } else {
            right_col = right_col.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(theme.colors.foreground.secondary)
                    .child(svg_icon("icons/diff_split.svg", theme.colors.foreground.disabled, px(28.0)))
                    .child("从左侧选择文件开始审阅（J/K 切文件 · V 标已审 · 右键快捷操作）"),
            );
        }

        main_split = main_split.child(right_col);

        div()
            .id("gitspace_ai_review_root")
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_review_key_down))
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas)
            .text_color(theme.colors.foreground.primary)
            .child(top_bar)
            .when(self.pick_panel.is_some(), |d| d.child(self.render_picks(theme, cx)))
            .when(self.pick_panel.is_none() && self.debug_visible && !self.commit_repos.is_empty(), |d| d.child(self.command_panel(theme, cx)))
            .child(main_split)
    }
}

fn split_parent_and_name(rel_path: &str) -> (&str, &str) {
    match rel_path.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => (".", rel_path),
    }
}

/// Compare HEAD → index in the lower pane and index → worktree for partial edits above.
pub(super) fn load_old_and_new_text(
    file: &ReviewFileItem,
    scope: ReviewScope,
    base_revision: Option<&str>,
    template_branch: Option<&str>,
) -> (Arc<str>, Arc<str>) {
    let wt = Path::new(&file.worktree_path);
    if scope == ReviewScope::WorkingTree && file.staged && file.unstaged {
        let old = run_git(wt, &["show", &format!(":{}", file.rel_path)]).unwrap_or_default();
        let new = std::fs::read_to_string(wt.join(&file.rel_path)).unwrap_or_default();
        return (Arc::from(old), Arc::from(new));
    }
    if scope == ReviewScope::StagedOnly {
        let old = run_git(wt, &["show", &format!("HEAD:{}", file.rel_path)]).unwrap_or_default();
        let new = run_git(wt, &["show", &format!(":{}", file.rel_path)]).unwrap_or_default();
        return (Arc::from(old), Arc::from(new));
    }

    let base_ref = match scope {
        ReviewScope::WorkingTree | ReviewScope::StagedOnly => "HEAD".to_string(),
        ReviewScope::NetAgainstTemplate => {
            if let Some(rev) = base_revision.filter(|s| !s.trim().is_empty()) {
                if run_git_status_ok(wt, &["rev-parse", "--verify", "--quiet", rev]) {
                    rev.trim().to_string()
                } else if let Some(tpl) = template_branch {
                    if run_git_status_ok(wt, &["rev-parse", "--verify", "--quiet", tpl]) {
                        run_git(wt, &["merge-base", tpl, "HEAD"])
                            .map(|s| s.trim().to_string())
                            .unwrap_or_else(|_| "HEAD".to_string())
                    } else {
                        "HEAD".to_string()
                    }
                } else {
                    "HEAD".to_string()
                }
            } else if let Some(tpl) = template_branch {
                if run_git_status_ok(wt, &["rev-parse", "--verify", "--quiet", tpl]) {
                    run_git(wt, &["merge-base", tpl, "HEAD"])
                        .map(|s| s.trim().to_string())
                        .unwrap_or_else(|_| "HEAD".to_string())
                } else {
                    "HEAD".to_string()
                }
            } else {
                "HEAD".to_string()
            }
        }
    };

    let old = if file.status_code == "?" {
        String::new()
    } else {
        let spec = format!("{base_ref}:{}", file.rel_path);
        run_git(wt, &["show", &spec]).unwrap_or_default()
    };

    let abs = wt.join(&file.rel_path);
    let new = std::fs::read_to_string(&abs).unwrap_or_default();
    (Arc::from(old), Arc::from(new))
}
