use super::*;

impl AiWorkspaceView {
    /// Render document navigation alongside a draft editor or Markdown preview.
    pub(super) fn render_knowledge_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let query_active = !self.kn_search_input.read(cx).text().trim().is_empty();

        // Category filter bar
        let mut cat_bar = div().flex().items_center().gap(px(4.0)).flex_wrap();
        cat_bar = cat_bar.child(design::compact_action(
            "kn_cat_all",
            None,
            format!("全部 ({})", self.kn_stats.total_docs),
            false,
            self.kn_category_filter.is_none(),
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| {
                this.kn_category_filter = None;
                this.reload_knowledge_async(false, cx);
            },
        ));
        for (cat, cnt) in &self.kn_stats.categories {
            let active = self.kn_category_filter.as_deref() == Some(cat.as_str());
            let cat_s = cat.clone();
            cat_bar = cat_bar.child(design::compact_action(
                format!("kn_cat_{cat}"),
                None,
                format!("{cat} ({cnt})"),
                false,
                active,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.kn_category_filter = Some(cat_s.clone());
                    this.reload_knowledge_async(false, cx);
                },
            ));
        }

        // Bound GPUI elements per render without making the rest of a large vault unreachable.
        const PAGE_SIZE: usize = 100;
        let pages = self.kn_docs.len().div_ceil(PAGE_SIZE);
        if !query_active && pages > 1 {
            let page = self.kn_page;
            let mut pager = div().flex().items_center().gap(px(6.0))
                .text_size(theme.ui_text(12.0))
                .child(format!("第 {} / {} 页", page + 1, pages));
            for (id, label, next) in [
                ("kn_prev", "上一页", page.checked_sub(1)),
                ("kn_next", "下一页", (page + 1 < pages).then_some(page + 1)),
            ] {
                if let Some(index) = next {
                    pager = pager.child(design::compact_action(
                        id, None, label, false, false, false, None, theme, cx,
                        move |this, _, _, cx| {
                            this.kn_page = index;
                            cx.notify();
                        },
                    ));
                }
            }
            cat_bar = cat_bar.child(pager);
        }

        // Document / Search hit list
        let mut list = div()
            .id(SharedString::from(format!("kn_doc_list_{}", self.kn_page)))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if query_active {
            if self.kn_hits.is_empty() {
                list = list.child(
                    div()
                        .p_4()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("未检索到匹配的知识文档"),
                );
            } else {
                for (idx, hit) in self.kn_hits.iter().enumerate() {
                    let selected = self.kn_selected_path.as_deref() == Some(hit.rel_path.as_str());
                    let rel = hit.rel_path.clone();
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("kn_hit_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .bg(if selected {
                                theme.colors.accent.subtle_background
                            } else {
                                theme.colors.surface.canvas.opacity(0.0)
                            })
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_knowledge_doc_async(rel.clone(), cx);
                            }))
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(hit.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.accent.foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("{}:L{}", hit.rel_path, hit.match_line)),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(hit.snippet.clone()),
                            ),
                    );
                }
            }
        } else if self.kn_docs.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child(if self.kn_loading {
                        "正在建立工作空间知识库中文全文索引，请稍候…"
                    } else {
                        "当前工作空间 knowledge/ 与 docs/ 下暂无文档，可点击「+ 新建」开始沉淀。"
                    }),
            );
        } else {
            for (idx, doc) in self.kn_docs.iter().enumerate().skip(self.kn_page * PAGE_SIZE).take(PAGE_SIZE) {
                let selected = self.kn_selected_path.as_deref() == Some(doc.rel_path.as_str());
                let rel = doc.rel_path.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("kn_doc_{idx}")))
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(if selected {
                            theme.colors.accent.subtle_background
                        } else {
                            theme.colors.surface.canvas.opacity(0.0)
                        })
                        .hover_style(move |s| s.bg(theme.hover_overlay()))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_knowledge_doc_async(rel.clone(), cx);
                        }))
                        .child(
                            div()
                                .text_size(theme.ui_text(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.emphasis)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(doc.title.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(theme.ui_text(10.5))
                                .text_color(theme.colors.foreground.secondary)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(doc.rel_path.clone()),
                                )
                                .child(format!("{} 行", doc.line_count)),
                        ),
                );
            }
        }

        let kn_w = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .knowledge_tree_width;
        let kn_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .knowledge_tree_collapsed;

        let left_pane = div()
            .w(px(kn_w))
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
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "知识文档 ({} 篇 · {} KB)",
                                        self.kn_stats.total_docs,
                                        self.kn_stats.total_bytes / 1024
                                    )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .child(design::icon_toolbar_btn(
                                        "kn_reindex_btn",
                                        "icons/refresh.svg",
                                        "增量重建知识库 FTS5 索引",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| this.reload_knowledge_async(true, cx),
                                    ))
                                    .child(design::compact_action(
                                        "kn_new_doc_btn",
                                        Some("icons/file_plus.svg"),
                                        "新建",
                                        true,
                                        false,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.kn_show_new_form = !this.kn_show_new_form;
                                            cx.notify();
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        "kn_collapse_btn",
                                        "icons/chevron_left.svg",
                                        "收起文档目录以专注全宽阅读",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.state_entity.update(cx, |s, cx| {
                                                s.settings.layout.knowledge_tree_collapsed = true;
                                                let _ = s.save_settings();
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(self.kn_search_input.clone())
                    .child(cat_bar),
            )
            .child(list);

        // Right pane: new doc form OR native MarkdownView preview
        let mut right_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas);

        if self.kn_show_new_form {
            right_pane = right_pane.child(
                div().p_4().child(
                    design::elevated_card(theme)
                        .child(
                            div()
                                .text_size(theme.ui_text(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child("新建 / 更新工作空间知识文档"),
                        )
                        .child(self.kn_new_path_input.clone())
                        .child(self.kn_new_body_input.clone())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(design::compact_action(
                                    "kn_save_new_btn",
                                    Some("icons/check.svg"),
                                    "保存并写入索引",
                                    true,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| this.save_new_knowledge_doc_async(cx),
                                ))
                                .child(design::compact_action(
                                    "kn_cancel_new_btn",
                                    None,
                                    "取消",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.kn_show_new_form = false;
                                        cx.notify();
                                    },
                                )),
                        ),
                ),
            );
        } else if let Some(ref doc) = self.kn_active_doc {
            let abs_path = ws.config.root_dir.join(&doc.rel_path);
            let abs_finder = abs_path.clone();
            let rel_copy = doc.rel_path.clone();
            let ed = self.state_entity.read(cx).settings.external_editor_app.clone();

            right_pane = right_pane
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
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(theme.ui_text(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.colors.foreground.emphasis)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(doc.rel_path.clone()),
                                )
                                .child(design::semantic_pill(
                                    format!("{} 行 · {}", doc.total_lines, doc.kind),
                                    theme.colors.status.info,
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(design::compact_action(
                                    "kn_open_ed",
                                    Some("icons/open_external.svg"),
                                    format!("用 {} 编辑", app_display_name(&ed)),
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |_, _, _, _| {
                                        let _ = open_in_external_app(&ed, &abs_path);
                                    },
                                ))
                                .child(design::icon_toolbar_btn(
                                    "kn_open_finder",
                                    "icons/folder.svg",
                                    "在访达中显示",
                                    false,
                                    theme,
                                    cx,
                                    move |_, _, _, _| {
                                        let _ = open_in_external_app("Finder", &abs_finder);
                                    },
                                ))
                                .child(design::icon_toolbar_btn(
                                    "kn_copy_path",
                                    "icons/copy.svg",
                                    "复制文档相对路径",
                                    false,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            rel_copy.clone(),
                                        ));
                                        let _ = this.context.window.notify("已复制文档路径", cx);
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .id("kn_md_scroll")
                        .track_scroll(&self.kn_scroll_handle)
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_5()
                        .when_some(self.kn_md_view.as_ref(), |d, mv| d.child(mv.view())),
                );
        } else {
            right_pane = right_pane.child(
                div()
                    .p_6()
                    .text_size(theme.ui_text(13.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("在左侧选择一篇知识文档，即可原生渲染 Markdown、Mermaid 图表与 SQL 代码块。"),
            );
        }

        let mut row = div().flex_1().min_h_0().flex();
        if kn_collapsed {
            row = row.child(design::collapsed_pane_rail(
                "kn_expand_rail",
                "icons/book.svg",
                format!("展开知识库文档目录 ({} 篇)", self.kn_stats.total_docs),
                Some(self.kn_stats.total_docs),
                theme,
                cx,
                |this, _, _, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.knowledge_tree_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == WorkspaceSplitKey::KnowledgeTree);
            row = row.child(left_pane).child(design::vertical_resize_splitter(
                "kn_tree_splitter",
                WorkspaceSplitKey::KnowledgeTree,
                200.0,
                540.0,
                288.0,
                dragging,
                theme,
                cx,
                |this, cx| {
                    this.state_entity
                        .read(cx)
                        .settings
                        .layout
                        .knowledge_tree_width
                },
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.knowledge_tree_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.knowledge_tree_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        }
        row.child(right_pane).into_any_element()
    }
}
