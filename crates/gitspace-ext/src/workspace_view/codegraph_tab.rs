use super::*;

impl AiWorkspaceView {
    pub(super) fn render_codegraph_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let is_indexing = self
            .state_entity
            .read(cx)
            .codegraph_indexing
            .contains(&ws.config.id);

        let stats_line = match &self.cg_stats {
            Some(st) => format!(
                "{} 文件 · {} 符号 · {} REST · {} SQL表",
                st.total_files, st.total_symbols, st.total_endpoints, st.total_tables
            ),
            None => "正在加载代码图谱索引…".to_string(),
        };

        let mut mode_bar = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for &(mode, label) in &[
            (CodeGraphPerspective::Overview, "全景拓扑"),
            (CodeGraphPerspective::Symbols, "符号检索"),
            (CodeGraphPerspective::Endpoints, "REST 端点"),
            (CodeGraphPerspective::SqlTables, "SQL 表"),
        ] {
            mode_bar = mode_bar.child(design::compact_action(
                format!("cg_mode_{label}"),
                None,
                label,
                false,
                self.cg_perspective == mode,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.cg_perspective = mode;
                    this.reload_codegraph_list_async(cx);
                },
            ));
        }

        let mut left_list = div()
            .id("cg_left_list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        match self.cg_perspective {
            CodeGraphPerspective::Overview => {
                if let Some(ref ov) = self.cg_overview {
                    for (idx, repo) in ov.repositories.iter().enumerate() {
                        let first_ep = repo.key_entrypoints.first().cloned();
                        let has_endpoints = repo.endpoint_count > 0;
                        let filter_seed = if has_endpoints {
                            String::new()
                        } else {
                            repo.repo_id.clone()
                        };
                        left_list = left_list.child(
                            div()
                                .id(SharedString::from(format!("cg_ov_repo_{idx}")))
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(theme.colors.stroke.subtle)
                                .bg(theme.colors.surface.raised)
                                .hover_style(move |s| {
                                    s.border_color(theme.colors.accent.foreground.opacity(0.45))
                                        .bg(theme.hover_overlay())
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cg_perspective = if has_endpoints {
                                        CodeGraphPerspective::Endpoints
                                    } else {
                                        CodeGraphPerspective::Symbols
                                    };
                                    this.cg_search_input
                                        .update(cx, |i, cx| i.set_text(filter_seed.clone(), cx));
                                    this.reload_codegraph_list_async(cx);
                                }))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child(format!("{} · {}", repo.repo_id, repo.name)),
                                        )
                                        .child(design::semantic_pill(
                                            repo.kind.clone(),
                                            theme.colors.status.info,
                                            theme,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(format!(
                                            "{} 文件 · {} 符号 · {} 端点",
                                            repo.file_count, repo.symbol_count, repo.endpoint_count
                                        )),
                                )
                                .when_some(first_ep, |d, ep| {
                                    d.child(
                                        div()
                                            .text_size(theme.ui_text(10.5))
                                            .text_color(theme.colors.foreground.secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(ep),
                                    )
                                }),
                        );
                    }
                }
            }
            CodeGraphPerspective::Symbols => {
                for (idx, sym) in self.cg_symbols.iter().enumerate() {
                    let target = sym.name.clone();
                    let title = format!("符号链路 · {} ({})", sym.name, sym.repo_id);
                    let abs = PathBuf::from(&sym.abs_path);
                    left_list = left_list.child(
                        div()
                            .id(SharedString::from(format!("cg_sym_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_codegraph_target_async(
                                    target.clone(),
                                    title.clone(),
                                    Some(abs.clone()),
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.emphasis)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(sym.name.clone()),
                                    )
                                    .child(design::semantic_pill(
                                        sym.kind.clone(),
                                        theme.colors.status.info,
                                        theme,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("[{}] {}:{}", sym.repo_id, sym.rel_path, sym.start_line)),
                            ),
                    );
                }
            }
            CodeGraphPerspective::Endpoints => {
                for (idx, ep) in self.cg_endpoints.iter().enumerate() {
                    let route = ep.route_path.clone().unwrap_or_else(|| ep.name.clone());
                    let target = route.clone();
                    let title = format!("REST 契约 · {route}");
                    let abs = PathBuf::from(&ep.abs_path);
                    left_list = left_list.child(
                        div()
                            .id(SharedString::from(format!("cg_ep_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_codegraph_target_async(
                                    target.clone(),
                                    title.clone(),
                                    Some(abs.clone()),
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.accent.foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(route),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("[{}] {} ({})", ep.repo_id, ep.name, ep.rel_path)),
                            ),
                    );
                }
            }
            CodeGraphPerspective::SqlTables => {
                for (idx, tbl) in self.cg_tables.iter().enumerate() {
                    let target = tbl.table_name.clone();
                    let title = format!("SQL 表依赖 · {}", tbl.table_name);
                    left_list = left_list.child(
                        div()
                            .id(SharedString::from(format!("cg_tbl_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_codegraph_target_async(
                                    target.clone(),
                                    title.clone(),
                                    None,
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.emphasis)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(tbl.table_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(10.5))
                                            .text_color(theme.colors.foreground.secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(format!("[{}] {}", tbl.repo_id, tbl.rel_path)),
                                    ),
                            )
                            .child(design::semantic_pill(
                                format!("{} 引用", tbl.ref_count),
                                theme.colors.status.warning,
                                theme,
                            )),
                    );
                }
            }
        }

        let cg_w = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .codegraph_rail_width;
        let cg_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .codegraph_rail_collapsed;

        let ws_cfg_inc = ws.config.clone();
        let ws_cfg_full = ws.config.clone();
        let left_pane = div()
            .w(px(cg_w))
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
                                    .child("代码图谱索引"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .when(is_indexing, |d| {
                                        d.child(design::busy_spinner(
                                            "cg_idx_spin",
                                            theme.colors.accent.foreground,
                                            13.0,
                                        ))
                                    })
                                    .child(design::compact_action(
                                        "cg_inc_rebuild",
                                        Some("icons/refresh.svg"),
                                        "增量",
                                        false,
                                        false,
                                        false,
                                        Some("增量扫描变更源码并更新代码图谱".into()),
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            rebuild_codegraph_for(
                                                ws_cfg_inc.clone(),
                                                None,
                                                false,
                                                Some(&this.context.window),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::compact_action(
                                        "cg_full_rebuild",
                                        None,
                                        "全量",
                                        false,
                                        false,
                                        false,
                                        Some("全量重建所有子仓代码图谱索引".into()),
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            rebuild_codegraph_for(
                                                ws_cfg_full.clone(),
                                                None,
                                                true,
                                                Some(&this.context.window),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        "cg_collapse_btn",
                                        "icons/chevron_left.svg",
                                        "收起索引列表以全宽查看拓扑图与详情",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.state_entity.update(cx, |s, cx| {
                                                s.settings.layout.codegraph_rail_collapsed = true;
                                                let _ = s.save_settings();
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(stats_line),
                    )
                    .child(mode_bar)
                    .when(self.cg_perspective != CodeGraphPerspective::Overview, |d| {
                        d.child(self.cg_search_input.clone())
                    }),
            )
            .child(left_list);

        // Right pane: Mermaid Flowchart + structured Markdown rendered by native MarkdownView
        let md_for_copy = self.cg_active_markdown.clone();
        let def_open_opt = self.cg_active_def_path.clone();
        let ed_cg = self.state_entity.read(cx).settings.external_editor_app.clone();

        let right_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas)
            .child(
                div()
                    .h(px(36.0))
                    .px_4()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.colors.foreground.emphasis)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(self.cg_selected_title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(def_open_opt, |d, abs| {
                                let ed = ed_cg.clone();
                                d.child(design::compact_action(
                                    "cg_open_def_file",
                                    Some("icons/open_external.svg"),
                                    format!("在 {} 打开定义", app_display_name(&ed)),
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |_, _, _, _| {
                                        let _ = open_in_external_app(&ed, &abs);
                                    },
                                ))
                            })
                            .child(design::compact_action(
                                "cg_copy_md_ai",
                                Some("icons/copy.svg"),
                                "复制上下文给 AI",
                                false,
                                false,
                                false,
                                Some("复制 Mermaid 调用链路与引用清单为 Markdown".into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        md_for_copy.clone(),
                                    ));
                                    let _ = this
                                        .context
                                        .window
                                        .notify("已复制代码图谱上下文给 AI", cx);
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .id("cg_md_scroll")
                    .track_scroll(&self.cg_scroll_handle)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .when_some(self.cg_md_view.as_ref(), |d, mv| d.child(mv.view())),
            );

        let mut row = div().flex_1().min_h_0().flex();
        if cg_collapsed {
            row = row.child(design::collapsed_pane_rail(
                "cg_expand_rail",
                "icons/code.svg",
                "展开代码图谱索引与检索面板",
                self.cg_stats.as_ref().map(|s| s.total_endpoints),
                theme,
                cx,
                |this, _, _, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.codegraph_rail_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == WorkspaceSplitKey::CodeGraphRail);
            row = row.child(left_pane).child(design::vertical_resize_splitter(
                "cg_rail_splitter",
                WorkspaceSplitKey::CodeGraphRail,
                220.0,
                560.0,
                312.0,
                dragging,
                theme,
                cx,
                |this, cx| {
                    this.state_entity
                        .read(cx)
                        .settings
                        .layout
                        .codegraph_rail_width
                },
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.codegraph_rail_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.codegraph_rail_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        }
        row.child(right_pane).into_any_element()
    }
}
