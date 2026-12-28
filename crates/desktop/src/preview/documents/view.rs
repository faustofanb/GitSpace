//! 文档栏、正文和可停靠的本区关系。复用工作区的标题栏、列表行、空态与反馈。

use super::*;
use crate::preview::{git::syntax::Lang, settings::SettingsSection};
use gitspace_domain::documents::{ProjectRole, project_role};
use gpui_kit::component::{input::Input, tooltip::Tooltip};

/// 同一文档类型在列表、编辑器和新建菜单使用相同的短名称。
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Requirement => "需求",
        Kind::Knowledge => "知识",
        Kind::Project => "项目",
    }
}

/// 按文档格式与类型返回语义徽章（脚本与纯图片分别显示扩展名语义徽章）。
fn doc_badge(page: &Page, cx: &App) -> Div {
    if page.document.format.is_image() {
        return shell::badge(page.document.format.badge_label(), shell::Tone::Success, cx);
    }
    if page.document.format.is_script() {
        return shell::badge(page.document.format.badge_label(), shell::Tone::Primary, cx);
    }
    let (text, tone) = match page.document.kind {
        Kind::Requirement => ("需求", shell::Tone::Primary),
        Kind::Knowledge => ("知识", shell::Tone::Neutral),
        Kind::Project => match project_role(&page.path, &page.document.title) {
            ProjectRole::Architecture => ("架构", shell::Tone::Primary),
            ProjectRole::Spec => ("规范", shell::Tone::Warning),
            ProjectRole::General => ("项目", shell::Tone::Success),
        },
    };
    shell::badge(text, tone, cx)
}

/// 渲染只读脚本文档的虚拟化带行号词法高亮代码块（复用缓存行，避免大脚本高频重绘卡顿）。
fn render_script_viewer(
    page: &Page,
    disk_path: &Path,
    cached_lines: CachedScriptLines,
    scroll: &UniformListScrollHandle,
    cx: &App,
) -> Div {
    let line_count = cached_lines.len();
    let gutter_w = px(((line_count.max(1).to_string().len() as f32) * 8.0 + 18.0).max(36.0));
    let full_text = SharedString::from(page.raw.to_string());
    let mono_family = cx.theme().mono_font_family.clone();
    let mono_size = cx.theme().mono_font_size;
    let gutter_color = cx.theme().muted_foreground.opacity(0.65);
    let list_id = SharedString::from(format!("script-ulist-{}", page.document.key.id));
    let list_el = uniform_list(list_id, line_count, move |range, _, _| {
        range
            .filter_map(|idx| {
                let (text, hl) = cached_lines.get(idx)?;
                let styled = if hl.is_empty() {
                    StyledText::new(text.clone())
                } else {
                    StyledText::new(text.clone()).with_highlights(hl.clone())
                };
                Some(
                    h_flex()
                        .w_full()
                        .h(px(20.))
                        .items_center()
                        .px_2()
                        .child(
                            div()
                                .w(gutter_w)
                                .flex_shrink_0()
                                .pr_2()
                                .text_right()
                                .font_family(mono_family.clone())
                                .text_size(mono_size)
                                .text_color(gutter_color)
                                .child(format!("{}", idx + 1)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_family.clone())
                                .text_size(mono_size)
                                .child(styled),
                        ),
                )
            })
            .collect()
    })
    .track_scroll(scroll)
    .w_full()
    .flex_1()
    .min_h(px(320.))
    .max_h(px(720.));
    let _ = Lang::from_path(&page.path);
    v_flex()
        .w_full()
        .rounded(px(8.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.18))
        .overflow_hidden()
        .child(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.32))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(shell::icon(shell::file_icon(&page.path)).size(px(13.)))
                        .child(doc_badge(page, cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(disk_path.display().to_string()),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{line_count} 行")),
                        )
                        .child(
                            shell::CopyButton::new(SharedString::from(format!(
                                "copy-script-{}",
                                page.document.key.id
                            )))
                            .value(full_text)
                            .tooltip("复制脚本全文"),
                        ),
                ),
        )
        .child(list_el)
}

impl WorkspacePreview {
    /// 跳转本区引用时允许切换文档：自动暂存当前脏编辑缓冲、解除不匹配的过滤并异步预热附件元数据。
    pub(super) fn select_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let req_prefetch = {
            let Some(desk) = &mut self.desk else { return };
            let Some(target) = desk.opened.shelf.library.pages.get(id).cloned() else {
                return;
            };
            desk.stash_active_editor();
            desk.highlight_slug = None;
            desk.push_history(id);
            if !desk.doc_filter.matches(&target) {
                desk.doc_filter = DocFilter::All;
            }
            if !desk.matches_tags(&target) {
                desk.tag_filters.clear();
            }
            if !desk.visible.iter().any(|s| s == id) {
                desk.search.update(cx, |s, cx| s.set_value("", window, cx));
                desk.display(
                    desk.opened.shelf.library.pages.keys().cloned().collect(),
                    false,
                    cx,
                );
            }
            desk.selected = Some(id.to_owned());
            let mut restored_focus = None;
            if let Some(buf) = desk.draft_buffers.remove(id) {
                restored_focus = Some(if buf.mode == EditorMode::Script || buf.yaml {
                    buf.raw.read(cx).focus_handle(cx)
                } else {
                    buf.body.read(cx).focus_handle(cx)
                });
                desk.editor = Some(buf);
                desk.schedule_split_preview(cx);
            } else {
                desk.reset_body_scroll();
            }
            desk.unfold_ancestors(id, cx);
            desk.warm_selected(cx.theme().is_dark());
            if let Some(pos) = desk.doc_row_index(id) {
                desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            (desk.owner_req_dir(&target), restored_focus)
        };
        self.ensure_selected_assets(window, cx);
        if let Some((rid, rdir)) = req_prefetch.0 {
            self.ensure_req_artifacts(rid, rdir, window, cx);
        }
        if let Some(fh) = req_prefetch.1 {
            fh.focus(window, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// 输入框有焦点时不接管方向键。目录树模式下仅在文档叶子节点间上下移动。
    pub(in crate::preview) fn navigate_documents(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &self.desk else { return };
        let doc_ids: Vec<&str> = desk
            .tree_rows
            .iter()
            .filter_map(|row| match row {
                DocTreeRow::Doc { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if doc_ids.is_empty() {
            return;
        }
        let pos = doc_ids
            .iter()
            .position(|s| Some(*s) == desk.selected.as_deref())
            .unwrap_or(0);
        let next = match key {
            "up" => pos.saturating_sub(1),
            "down" => (pos + 1).min(doc_ids.len() - 1),
            "enter"
                if desk
                    .page()
                    .is_some_and(|p| p.document.write_policy.is_writable()) =>
            {
                return self.start_editor(None, window, cx);
            }
            _ => return,
        };
        if let Some(id) = doc_ids.get(next).copied().map(str::to_owned) {
            self.select_page(&id, window, cx);
        }
    }

    /// 文档、知识、脚本与当前需求会话子文档共用新建入口。
    fn new_menu(&self, desk: &Desk, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        let active_req_ctx = desk.page().and_then(|p| desk.owner_req_dir(p));
        Button::new("new-document")
            .small()
            .primary()
            .label("新建")
            .disabled(self.busy() || self.has_active_doc_editor() || desk.frozen.is_some())
            .child(shell::icon("chevron-down"))
            .dropdown_menu(move |mut menu, _, _| {
                for kind in [Kind::Requirement, Kind::Knowledge] {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::new(format!("{}文档", label(kind))).on_click(
                        move |_, window, cx| {
                            let _ = owner
                                .update(cx, |view, cx| view.start_editor(Some(kind), window, cx));
                        },
                    ));
                }
                let owner_script = owner.clone();
                menu = menu.item(PopupMenuItem::new("脚本文档（SQL/脚本）").on_click(
                    move |_, window, cx| {
                        let _ = owner_script.update(cx, |view, cx| {
                            view.start_new_file_editor(
                                EditorMode::Script,
                                Kind::Knowledge,
                                None,
                                None,
                                "sql",
                                window,
                                cx,
                            );
                        });
                    },
                ));
                if let Some((req_id, req_dir)) = active_req_ctx.clone() {
                    let owner_sub = owner.clone();
                    let req_id_sub = req_id.clone();
                    let req_dir_sub = req_dir.clone();
                    let owner_rs = owner.clone();
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("当前需求子文档（自动编号）").on_click(
                            move |_, window, cx| {
                                let _ = owner_sub.update(cx, |view, cx| {
                                    view.start_new_file_editor(
                                        EditorMode::Markdown,
                                        Kind::Knowledge,
                                        Some(req_dir_sub.clone()),
                                        Some(req_id_sub.clone()),
                                        "md",
                                        window,
                                        cx,
                                    );
                                });
                            },
                        ))
                        .item(PopupMenuItem::new("当前需求脚本（SQL）").on_click(
                            move |_, window, cx| {
                                let _ = owner_rs.update(cx, |view, cx| {
                                    view.start_new_file_editor(
                                        EditorMode::Script,
                                        Kind::Knowledge,
                                        Some(req_dir.clone()),
                                        Some(req_id.clone()),
                                        "sql",
                                        window,
                                        cx,
                                    );
                                });
                            },
                        ));
                }
                menu
            })
            .into_any_element()
    }

    /// 虚拟列表只构造屏幕可见项。默认按目录树分组展示文档库、额外目录与项目文档。
    fn document_list(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let disabled = self.busy() || self.editing();
        let issues = &desk.opened.shelf.library.issues;
        let grouping = desk.grouping;
        let tree_mode = grouping != DocTreeGrouping::Flat;
        let active_filter = desk.doc_filter;
        let show_hidden = desk.show_hidden;
        let mut filter_bar = h_flex()
            .w_full()
            .px_2()
            .pb_1p5()
            .gap(px(3.))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.55));
        for (i, flt) in [
            DocFilter::All,
            DocFilter::Requirements,
            DocFilter::Knowledge,
            DocFilter::Scripts,
            DocFilter::Images,
            DocFilter::Project,
        ]
        .into_iter()
        .enumerate()
        {
            let on = active_filter == flt;
            let mut btn = Button::new(("doc-filter", i))
                .xsmall()
                .label(flt.label())
                .disabled(disabled);
            btn = if on { btn.primary() } else { btn.ghost() };
            filter_bar = filter_bar.child(btn.on_click(cx.listener(move |view, _, _, cx| {
                if let Some(desk) = &mut view.desk {
                    desk.doc_filter = flt;
                    desk.filter(cx);
                    cx.notify();
                }
            })));
        }
        if !desk.available_tags.is_empty() {
            let owner_read = cx.weak_entity();
            let owner_toggle = cx.weak_entity();
            let owner_clear = cx.weak_entity();
            let owner_mode = cx.weak_entity();
            filter_bar = filter_bar.child(h_flex().flex_1().min_w_0().justify_end().child(
                shell::tag_filter_inline(
                    "doc-tag-filter",
                    disabled,
                    &desk.available_tags,
                    &desk.tag_filters,
                    desk.tag_match_all,
                    move |cx| {
                        owner_read
                            .upgrade()
                            .and_then(|ent| {
                                ent.read(cx).desk.as_ref().map(|d| {
                                    (
                                        d.available_tags.clone(),
                                        d.tag_filters.clone(),
                                        d.tag_match_all,
                                    )
                                })
                            })
                            .unwrap_or_default()
                    },
                    move |key, _, cx| {
                        let _ = owner_toggle.update(cx, |v, cx| {
                            if let Some(d) = &mut v.desk {
                                if !d.tag_filters.remove(&key) {
                                    d.tag_filters.insert(key);
                                }
                                d.filter(cx);
                                cx.notify();
                            }
                        });
                    },
                    move |_, cx| {
                        let _ = owner_clear.update(cx, |v, cx| {
                            if let Some(d) = &mut v.desk {
                                d.tag_filters.clear();
                                d.filter(cx);
                                cx.notify();
                            }
                        });
                    },
                    move |_, cx| {
                        let _ = owner_mode.update(cx, |v, cx| {
                            if let Some(d) = &mut v.desk {
                                d.tag_match_all = !d.tag_match_all;
                                d.filter(cx);
                                cx.notify();
                            }
                        });
                    },
                    cx,
                ),
            ));
        }
        let list_focus = desk.list_focus.clone();
        let mut list = shell::pane(cx)
            .track_focus(&list_focus)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("文档  {}", desk.visible.len())))
                    .child(
                        shell::tool(
                            "toggle-doc-hidden",
                            if show_hidden { "eye" } else { "eye-off" },
                            if show_hidden {
                                "隐藏已忽略目录"
                            } else {
                                "显示已隐藏目录"
                            },
                        )
                        .disabled(disabled)
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(desk) = &mut view.desk {
                                desk.show_hidden = !desk.show_hidden;
                                desk.rebuild_tree(cx);
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        shell::tool(
                            "toggle-doc-tree",
                            match grouping {
                                DocTreeGrouping::Semantic => "layers",
                                DocTreeGrouping::Physical => "list-tree",
                                DocTreeGrouping::Flat => "list",
                            },
                            match grouping {
                                DocTreeGrouping::Semantic => "分组：语义四组（点击切至物理目录）",
                                DocTreeGrouping::Physical => "分组：物理目录（点击切至平铺列表）",
                                DocTreeGrouping::Flat => "分组：平铺列表（点击切至语义四组）",
                            },
                        )
                        .disabled(disabled)
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(desk) = &mut view.desk {
                                let next = desk.grouping.next();
                                desk.grouping = next;
                                desk.rebuild_tree(cx);
                                view.ui_state.doc_tree_grouping = next.as_str().into();
                                view.persist_ui_state(cx);
                                cx.notify();
                            }
                        })),
                    )
                    .when(tree_mode, |bar| {
                        bar.child(
                            shell::tool(
                                "toggle-doc-fold-all",
                                if desk.folded.is_empty() {
                                    "chevrons-down-up"
                                } else {
                                    "chevrons-up-down"
                                },
                                if desk.folded.is_empty() {
                                    "折叠全部子目录"
                                } else {
                                    "展开全部目录"
                                },
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(desk) = &mut view.desk {
                                    desk.toggle_collapse_all(cx);
                                    view.ui_state.doc_folded_dirs =
                                        desk.folded.iter().cloned().collect();
                                    view.persist_ui_state(cx);
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .child(
                        shell::tool("refresh-documents", "refresh-cw", "核对本区文档   ⌘R")
                            .disabled(disabled)
                            .on_click(cx.listener(|view, _, window, cx| view.refresh(window, cx))),
                    )
                    .child(
                        shell::tool("open-doc-settings", "settings", "文档库设置")
                            .disabled(disabled)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_settings_section(SettingsSection::Documents, window, cx)
                            })),
                    )
                    .child(self.new_menu(desk, cx)),
            )
            .child(
                div().p_2().pb_1().child(
                    Input::new(&desk.search)
                        .small()
                        .cleanable(true)
                        .disabled(self.has_active_doc_editor())
                        .prefix(shell::icon("search")),
                ),
            )
            .child(filter_bar);
        if desk.editor.is_some() || !desk.draft_buffers.is_empty() || desk.opened.drafts.present() {
            list = list.child(self.draft_bar(cx));
        }
        if !issues.is_empty() {
            let mut problems = v_flex()
                .id("issues")
                .max_h(px(128.))
                .overflow_y_scroll()
                .mx_2()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(format!("{} 篇待核对 · 选择查看原文", issues.len()));
            for (index, (path, error)) in issues.iter().enumerate() {
                let path = path.to_owned();
                let note = format!("{} · {error}", path.display());
                problems =
                    problems.child(shell::text(("issue", index), note).flex_none().py_1().when(
                        !disabled,
                        |row| {
                            row.cursor_pointer().on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.inspect_issue(path.clone(), window, cx)
                                },
                            ))
                        },
                    ));
            }
            list = list.child(problems);
        }
        let searching_now = !desk.search.read(cx).value().trim().is_empty();
        if searching_now && !desk.search_hits.is_empty() {
            let mut hits_inner = v_flex().w_full().min_w_0().px_1().gap_0p5();
            for (idx, hit) in desk.search_hits.iter().enumerate() {
                let Some(pg) = desk.opened.shelf.library.pages.get(&hit.doc_id) else {
                    continue;
                };
                let doc_id = hit.doc_id.clone();
                let anchor = (!hit.anchor.is_empty()).then(|| hit.anchor.clone());
                let selected = desk.selected.as_deref() == Some(doc_id.as_str());
                let heading = hit.heading_path.clone();
                let snippet = hit.snippet.clone();
                let t = cx.theme();
                hits_inner = hits_inner.child(
                    v_flex()
                        .id(("search-hit", idx))
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .px_2()
                        .py_1p5()
                        .gap_0p5()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(selected, |r| r.bg(t.primary.opacity(0.12)))
                        .hover(|s| s.bg(t.muted.opacity(0.7)))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.select_page(&doc_id, w, cx);
                            if let Some(ref slug) = anchor {
                                let dark = cx.theme().is_dark();
                                if let Some(d) = &mut v.desk {
                                    d.scroll_to_heading(slug, dark);
                                    cx.notify();
                                }
                            }
                        }))
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(doc_badge(pg, cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(pg.document.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(t.muted_foreground)
                                        .child(format!("L{}", hit.line)),
                                ),
                        )
                        .when(!heading.is_empty(), |col| {
                            col.child(
                                div()
                                    .truncate()
                                    .text_size(px(10.))
                                    .text_color(t.primary)
                                    .child(heading),
                            )
                        })
                        .when(!snippet.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(snippet),
                            )
                        }),
                );
            }
            let hits_col = div()
                .id("doc-search-hits")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(hits_inner);
            list = list.child(hits_col);
        } else if desk.tree_rows.is_empty() {
            list = list.child(shell::empty(
                "file-search",
                "暂无匹配文档",
                "可清除搜索词或新建文档。",
                cx,
            ));
        } else {
            list = list.child(
                uniform_list(
                    "documents",
                    desk.tree_rows.len(),
                    cx.processor(|view, range: std::ops::Range<usize>, window, cx| {
                        let Some(desk) = &view.desk else {
                            return Vec::new();
                        };
                        let searching = !desk.search.read(cx).value().trim().is_empty();
                        range
                            .filter_map(|index| match desk.tree_rows.get(index)?.clone() {
                                DocTreeRow::Dir {
                                    key,
                                    name,
                                    depth,
                                    count,
                                    folded,
                                    root_kind,
                                    extra_id,
                                    req_id,
                                    hidden,
                                    rel_dir,
                                } => {
                                    let pad = px(6. + depth.min(8) as f32 * 14.);
                                    let chevron = if folded {
                                        "chevron-right"
                                    } else {
                                        "chevron-down"
                                    };
                                    let glyph = if extra_id.is_some() {
                                        "folder-plus"
                                    } else {
                                        match root_kind {
                                            Some(Kind::Project) => "folder-git-2",
                                            Some(_) => "book-open",
                                            None if folded => "folder",
                                            None => "folder-open",
                                        }
                                    };
                                    let hide_target = rel_dir.clone().or_else(|| {
                                        extra_id.as_ref().map(|eid| format!("@extra-root:{eid}"))
                                    });
                                    let req_add_dir = req_id.as_ref().and_then(|rid| {
                                        desk.opened
                                            .shelf
                                            .library
                                            .pages
                                            .get(rid)
                                            .and_then(|p| p.path.parent())
                                            .map(|d| (rid.clone(), d.to_path_buf()))
                                    });
                                    let mut row = shell::row(("doc-dir", index), false, false, cx)
                                        .pl(pad)
                                        .gap_1()
                                        .when(hidden, |r| r.opacity(0.65))
                                        .child(
                                            shell::icon(chevron)
                                                .size(px(12.))
                                                .flex_shrink_0()
                                                .text_color(cx.theme().muted_foreground),
                                        )
                                        .child(
                                            shell::icon(glyph)
                                                .size(px(14.))
                                                .flex_shrink_0()
                                                .text_color(if root_kind.is_some() {
                                                    cx.theme().primary
                                                } else {
                                                    cx.theme().muted_foreground
                                                }),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .text_xs()
                                                .when(root_kind.is_some(), |el| {
                                                    el.font_weight(FontWeight::SEMIBOLD)
                                                })
                                                .child(name),
                                        )
                                        .child(shell::count_badge(count, cx));
                                    if !view.editing()
                                        && let Some((rid, rdir)) = req_add_dir
                                    {
                                        row = row.child(
                                            Button::new(("doc-dir-add", index))
                                                .xsmall()
                                                .ghost()
                                                .icon(shell::icon("plus").size(px(11.)))
                                                .tooltip("在此需求目录新增子文档")
                                                .on_click(cx.listener(move |view, _, w, cx| {
                                                    view.start_new_file_editor(
                                                        EditorMode::Markdown,
                                                        Kind::Knowledge,
                                                        Some(rdir.clone()),
                                                        Some(rid.clone()),
                                                        "md",
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                        );
                                    }
                                    if !view.editing()
                                        && let Some(target) = hide_target
                                    {
                                        row = row.child(
                                            Button::new(("doc-dir-hide", index))
                                                .xsmall()
                                                .ghost()
                                                .icon(
                                                    shell::icon(if hidden {
                                                        "eye"
                                                    } else {
                                                        "eye-off"
                                                    })
                                                    .size(px(11.)),
                                                )
                                                .tooltip(if hidden {
                                                    "恢复显示此目录"
                                                } else {
                                                    "隐藏此目录"
                                                })
                                                .on_click(cx.listener(move |view, _, w, cx| {
                                                    view.toggle_hidden_dir(target.clone(), w, cx);
                                                })),
                                        );
                                    }
                                    if view.has_active_doc_editor() || searching {
                                        row = row.opacity(if view.has_active_doc_editor() {
                                            0.6
                                        } else {
                                            0.9
                                        });
                                    } else {
                                        row = row.on_click(cx.listener(move |view, _, _, cx| {
                                            if let Some(desk) = &mut view.desk {
                                                desk.toggle_folder(key.clone(), cx);
                                                view.ui_state.doc_folded_dirs =
                                                    desk.folded.iter().cloned().collect();
                                                view.persist_ui_state(cx);
                                                cx.notify();
                                            }
                                        }));
                                    }
                                    Some(row)
                                }
                                DocTreeRow::Doc { id, depth } => {
                                    let page = desk.opened.shelf.library.pages.get(&id)?;
                                    let selected = desk.selected.as_ref() == Some(&id);
                                    let focused = selected
                                        && (desk.list_focus.is_focused(window)
                                            || view.focus.is_focused(window));
                                    let pad = if desk.grouping != DocTreeGrouping::Flat {
                                        px(6. + depth.min(8) as f32 * 14. + 14.)
                                    } else {
                                        px(8.)
                                    };
                                    let rel_display = strip_project_prefix(&page.path)
                                        .unwrap_or(&page.path)
                                        .display()
                                        .to_string();
                                    let tags_line = if page.document.tags.is_empty() {
                                        String::new()
                                    } else {
                                        format!("\n标签：{}", page.document.tags.join("、"))
                                    };
                                    let tip = format!(
                                        "{} · {rel_display}{tags_line}",
                                        page.document.title
                                    );
                                    let is_script = !page.document.format.is_markdown();
                                    let is_dirty = desk.is_doc_dirty(&id);
                                    Some(
                                        shell::row(("document", index), selected, focused, cx)
                                            .pl(pad)
                                            .gap_1p5()
                                            .when(is_script, |r| {
                                                r.child(
                                                    shell::icon(shell::file_icon(&page.path))
                                                        .size(px(13.))
                                                        .flex_shrink_0(),
                                                )
                                            })
                                            .child(doc_badge(page, cx))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .truncate()
                                                    .text_xs()
                                                    .child(page.document.title.clone()),
                                            )
                                            .when(is_dirty, |r| {
                                                r.child(
                                                    div()
                                                        .w(px(6.))
                                                        .h(px(6.))
                                                        .flex_shrink_0()
                                                        .rounded_full()
                                                        .bg(cx.theme().primary),
                                                )
                                            })
                                            .children(page.document.tags.iter().take(2).map(
                                                |tag| {
                                                    div()
                                                        .flex_shrink_0()
                                                        .max_w(px(58.))
                                                        .truncate()
                                                        .px_1()
                                                        .h((crate::themes::type_scale(cx).micro
                                                            + px(6.))
                                                        .max(px(16.)))
                                                        .line_height(
                                                            (crate::themes::type_scale(cx).micro
                                                                + px(6.))
                                                            .max(px(16.)),
                                                        )
                                                        .rounded(px(4.))
                                                        .bg(cx.theme().primary.opacity(0.11))
                                                        .text_size(
                                                            crate::themes::type_scale(cx).micro,
                                                        )
                                                        .text_color(cx.theme().primary)
                                                        .child(tag.clone())
                                                },
                                            ))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(tip.clone()).build(window, cx)
                                            })
                                            .when(view.busy(), |row| {
                                                row.opacity(0.6).cursor_default()
                                            })
                                            .when(!view.busy(), |row| {
                                                row.on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        if let Some(desk) = &view.desk {
                                                            window.focus(&desk.list_focus, cx);
                                                        }
                                                        view.select_page(&id, window, cx)
                                                    },
                                                ))
                                            }),
                                    )
                                }
                            })
                            .collect()
                    }),
                )
                .track_scroll(&desk.scroll)
                .flex_1()
                .min_h_0()
                .mx_1(),
            );
        }
        let health_total = desk.opened.shelf.library.health_report().total_issues();
        let skipped_count = desk.opened.shelf.skipped_count;
        let truncated = desk.opened.shelf.truncated;
        let dot_color = if desk.frozen.is_some() {
            cx.theme().danger
        } else if desk.opened.shelf.warning.is_some() || desk.fallback || truncated {
            cx.theme().warning
        } else {
            cx.theme().success
        };
        let footer_label = if desk.frozen.is_some() {
            "快照已冻结".to_owned()
        } else if desk.opened.shelf.warning.is_some() || desk.fallback {
            format!("原文回退 · {} 篇", desk.opened.shelf.library.pages.len())
        } else {
            format!("{} 篇已索引", desk.opened.shelf.library.pages.len())
        };
        let skip_chip = (skipped_count > 0 || truncated).then(|| {
            let text = if truncated {
                format!("已截断 · 跳过 {skipped_count}")
            } else {
                format!("跳过 {skipped_count}")
            };
            Button::new("doc-footer-skipped")
                .xsmall()
                .ghost()
                .label(text)
                .tooltip("点击前往设置 → 文档与知识库调整扩展名与排除目录")
                .on_click(cx.listener(|v, _, w, cx| {
                    v.open_settings_section(super::settings::SettingsSection::Documents, w, cx);
                }))
        });
        list.child(
            shell::footer_bar(cx)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(footer_label),
                        )
                        .when_some(skip_chip, |row, chip| row.child(chip)),
                )
                .when(health_total > 0, |bar| {
                    bar.child(
                        Button::new("footer-health-badge")
                            .xsmall()
                            .ghost()
                            .label(format!("体检 {health_total}"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = &mut v.desk {
                                    d.right_tab = DocRightTab::Health;
                                    d.health_scope_all = true;
                                    v.ui_state.doc_right_tab = DocRightTab::Health.as_str().into();
                                    v.persist_ui_state(cx);
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(
                    Button::new("rebuild")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("refresh-ccw").size(px(12.)))
                        .tooltip("强制重建 SQLite FTS5 索引")
                        .disabled(disabled || !issues.is_empty())
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.refresh_documents(true, true, window, cx)
                        })),
                ),
        )
    }

    /// 渲染紧凑的「阅读 | 分屏 | 源码」三态分段切换控件。
    fn view_mode_segment(
        &self,
        active: DocViewMode,
        writable: bool,
        reason: Option<String>,
        cx: &Context<Self>,
    ) -> Div {
        let mut seg = shell::segmented_wrap(cx);
        for (mode, lbl) in [
            (DocViewMode::Reading, "阅读"),
            (DocViewMode::Split, "分屏"),
            (DocViewMode::Source, "源码"),
        ] {
            let on = active == mode;
            let blocked = !writable && mode == DocViewMode::Split;
            let mut item = shell::segmented_item(
                SharedString::from(format!("doc-mode-{}", mode.as_str())),
                on,
                cx,
            )
            .child(lbl);
            if blocked {
                let tip = reason
                    .clone()
                    .unwrap_or_else(|| "当前文档只读，无法分屏编辑".into());
                item = item
                    .opacity(0.45)
                    .cursor_default()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx));
            } else {
                item = item.on_click(cx.listener(move |v, _, w, cx| {
                    v.switch_view_mode(mode, w, cx);
                }));
            }
            seg = seg.child(item);
        }
        seg
    }

    /// 渲染编辑态面板：支持三态切换、非阻断外部变更横幅、防抖分屏预览、`[[` 双链补全与图片粘贴。
    fn editor_panel(&self, desk: &Desk, editor: &Editor, cx: &Context<Self>) -> Div {
        let new = editor.before.is_none();
        let is_script = editor.mode == EditorMode::Script;
        let is_subdoc = new && editor.target_dir.is_some() && !is_script;
        let verb = if new { "新建" } else { "编辑" };
        let heading = if is_script {
            format!("{verb}脚本")
        } else if is_subdoc {
            format!("{verb}子文档")
        } else if let Some(ref b) = editor.before {
            b.document.title.clone()
        } else {
            format!("{verb}{}", label(editor.kind))
        };
        let busy = self.busy();
        let show_code_only = is_script || editor.yaml || editor.view_mode == DocViewMode::Source;
        let active_mode = if is_script || editor.yaml {
            DocViewMode::Source
        } else {
            editor.view_mode
        };
        let owner_paste_raw = cx.weak_entity();
        let owner_paste_body = cx.weak_entity();

        let disk_banner: Option<Div> =
            (editor.disk_changed || editor.conflict.is_some()).then(|| {
                let t = cx.theme();
                let vault_recheck = desk.opened.vault.clone();
                let before_for_diff = editor.before.clone();
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.warning.opacity(0.45))
                    .bg(t.warning.opacity(0.1))
                    .child(
                        shell::icon("alert-triangle")
                            .size(px(13.))
                            .text_color(t.warning),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(t.foreground)
                            .child("磁盘文件已被外部修改，已保留本地草稿避免静默覆盖。"),
                    )
                    .when_some(before_for_diff, |bar, orig| {
                        let v_diff = vault_recheck.clone();
                        let expected_ws = v_diff.workspace();
                        bar.child(
                            Button::new("banner-smart-merge")
                                .xsmall()
                                .primary()
                                .label("智能三方合并")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let (local_text, warn_msg, draft_key) = match v
                                        .desk
                                        .as_ref()
                                        .and_then(|d| d.editor.as_ref().map(|e| (d, e)))
                                    {
                                        Some((d, e)) => match e.local(d, cx) {
                                            Ok(txt) => (txt, None, e.draft_key.clone()),
                                            Err(err) => (
                                                e.raw.read(cx).value().to_string(),
                                                Some(err),
                                                e.draft_key.clone(),
                                            ),
                                        },
                                        None => return,
                                    };
                                    if let Some(msg) = warn_msg {
                                        v.error = Some(format!(
                                            "局部语法未通过校验，已改用原始缓冲比对 · {msg}"
                                        ));
                                    }
                                    let v_bg = v_diff.clone();
                                    let p_bg = orig.path.clone();
                                    let opened_raw = orig.raw.clone();
                                    let task = cx.background_spawn(async move {
                                        v_bg.read_original(&p_bg).ok()
                                    });
                                    cx.spawn_in(w, async move |owner, cx| {
                                        let disk = task.await;
                                        let _ = cx.update(|w, cx| {
                                            let _ = owner.update(cx, |v, cx| {
                                                if v.workspace_key() != Some(expected_ws) {
                                                    return;
                                                }
                                                if !v
                                                    .desk
                                                    .as_ref()
                                                    .and_then(|d| d.editor.as_ref())
                                                    .is_some_and(|e| e.draft_key == draft_key)
                                                {
                                                    return;
                                                }
                                                let conflict = Conflict {
                                                    opened: opened_raw,
                                                    local: local_text.into(),
                                                    disk,
                                                };
                                                v.show_conflict_resolver(conflict, w, cx);
                                            });
                                        });
                                    })
                                    .detach();
                                })),
                        )
                    })
                    .child(
                        Button::new("banner-reload-disk")
                            .xsmall()
                            .ghost()
                            .label("放弃并重载")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.discard_editor(w, cx))),
                    )
            });

        let suggest_overlay: Option<Stateful<Div>> = editor.wiki_suggest.as_ref().map(|sug| {
            let t = cx.theme();
            let mut pop = v_flex()
                .id("wiki-autocomplete-popup")
                .w(px(320.))
                .max_h(px(220.))
                .overflow_y_scroll()
                .p_1()
                .gap_0p5()
                .rounded(px(6.))
                .border_1()
                .border_color(t.border)
                .bg(t.popover);
            for (idx, item) in sug.items.iter().enumerate() {
                let it = item.clone();
                let selected = idx == sug.selected;
                pop = pop.child(
                    h_flex()
                        .id(("wiki-sug", idx))
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .when(selected, |r| r.bg(t.primary.opacity(0.14)))
                        .hover(|s| s.bg(t.muted))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.apply_wiki_completion(&it, w, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(item.label.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(140.))
                                .truncate()
                                .text_size(px(10.))
                                .text_color(t.muted_foreground)
                                .child(item.detail.clone()),
                        ),
                );
            }
            pop
        });

        let owner_split_callout = cx.weak_entity();
        let split_callout_cb: CalloutToggleHandler = Rc::new(move |key, _, cx| {
            let _ = owner_split_callout.update(cx, |v, cx| {
                if let Some(d) = &mut v.desk {
                    if !d.toggled_callouts.remove(&key) {
                        d.toggled_callouts.insert(key);
                    }
                    cx.notify();
                }
            });
        });
        let preview_blocks = editor
            .split_preview_doc
            .as_ref()
            .map(|compiled| {
                let from_path = editor.before.as_ref().map(|b| b.path.clone());
                let preview_res = desk.link_preview_resolver(from_path.clone());
                let resolved_chk = desk.link_resolved_checker(from_path.clone());
                let img_res = from_path.map(|p| desk.image_resolver(p));
                let hooks = MarkdownRenderHooks {
                    link_preview: Some(&preview_res),
                    link_resolved: Some(&resolved_chk),
                    image_resolver: img_res.as_ref(),
                    toggled_callouts: Some(&desk.toggled_callouts),
                    on_toggle_callout: Some(&split_callout_cb),
                    highlight_slug: desk.highlight_slug.as_deref(),
                    ..MarkdownRenderHooks::default()
                };
                render_compiled_blocks(
                    &format!("md-split-{}", editor.draft_key),
                    compiled,
                    &hooks,
                    cx,
                )
            })
            .unwrap_or_default();

        shell::pane(cx)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(heading))
                    .when(!new && !is_script, |bar| {
                        bar.child(self.view_mode_segment(active_mode, true, None, cx))
                    })
                    .child(
                        Button::new("discard")
                            .xsmall()
                            .ghost()
                            .label("放弃")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|view, _, window, cx| view.discard_editor(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("save-document")
                            .xsmall()
                            .primary()
                            .label("保存 ⌘S")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|view, _, window, cx| view.save_editor(window, cx)),
                            ),
                    ),
            )
            .when_some(disk_banner, |panel, b| panel.child(b))
            .when(new && (is_script || is_subdoc), |panel| {
                let dir_label = editor
                    .target_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "知识目录（默认）".into());
                let owner_hint = editor
                    .owner_req
                    .as_deref()
                    .map(|r| format!("  ·  所属需求：{r}"))
                    .unwrap_or_default();
                panel.child(
                    v_flex()
                        .px_3()
                        .pt_2()
                        .pb_2()
                        .gap_1p5()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted.opacity(0.2))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(shell::icon("folder-open").size(px(12.)))
                                .child(format!("目标目录：{dir_label}{owner_hint}")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(52.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("文件名"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&editor.filename).small().disabled(busy)),
                                )
                                .child(
                                    div()
                                        .w(px(44.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("扩展名"),
                                )
                                .child(
                                    div().w(px(90.)).flex_shrink_0().child(
                                        Input::new(&editor.extension).small().disabled(busy),
                                    ),
                                ),
                        ),
                )
            })
            .when(show_code_only, |panel| {
                panel.child(
                    div().flex_1().min_h_0().child(
                        CodeEditor::new(&editor.raw)
                            .h(relative(1.))
                            .disabled(busy)
                            .on_paste(move |item, w, cx| {
                                owner_paste_raw
                                    .update(cx, |v, cx| v.handle_editor_paste(item, true, w, cx))
                                    .unwrap_or(false)
                            }),
                    ),
                )
            })
            .when(!show_code_only, |panel| {
                panel.child(
                    v_flex()
                        .p_3()
                        .gap_2()
                        .flex_1()
                        .min_h_0()
                        .when(new && !is_subdoc, |form| {
                            form.child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(52.))
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("文档 ID"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&editor.id).small().disabled(busy)),
                                    ),
                            )
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(52.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("标题"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&editor.title).small().disabled(busy)),
                                ),
                        )
                        .when(
                            new && !is_subdoc && editor.kind == Kind::Requirement,
                            |form| {
                                form.child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(52.))
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("简述"),
                                        )
                                        .child(div().flex_1().min_w_0().child(
                                            Input::new(&editor.slug).small().disabled(busy),
                                        )),
                                )
                            },
                        )
                        .when(editor.kind != Kind::Project, |form| {
                            form.child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(52.))
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("标签"),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&editor.tags)
                                                .small()
                                                .cleanable(true)
                                                .disabled(busy),
                                        ),
                                    ),
                            )
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_h_0()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_h_0()
                                                .w_full()
                                                .capture_key_down(cx.listener(
                                                    |v, ev: &KeyDownEvent, w, cx| {
                                                        if ev.keystroke.modifiers.modified() {
                                                            return;
                                                        }
                                                        let (action, picked) = {
                                                            let Some(desk) = &mut v.desk else {
                                                                return;
                                                            };
                                                            let Some(ed) = &mut desk.editor else {
                                                                return;
                                                            };
                                                            let Some(sug) = &mut ed.wiki_suggest
                                                            else {
                                                                return;
                                                            };
                                                            if sug.items.is_empty() {
                                                                return;
                                                            }
                                                            match ev.keystroke.key.as_str() {
                                                                "up" => {
                                                                    sug.selected =
                                                                        if sug.selected == 0 {
                                                                            sug.items.len() - 1
                                                                        } else {
                                                                            sug.selected - 1
                                                                        };
                                                                    (1u8, None)
                                                                }
                                                                "down" => {
                                                                    sug.selected = (sug.selected
                                                                        + 1)
                                                                        % sug.items.len();
                                                                    (1u8, None)
                                                                }
                                                                "enter" | "tab" => {
                                                                    let item = sug
                                                                        .items
                                                                        .get(sug.selected)
                                                                        .cloned();
                                                                    (2u8, item)
                                                                }
                                                                "escape" => {
                                                                    ed.wiki_suggest = None;
                                                                    (1u8, None)
                                                                }
                                                                _ => (0u8, None),
                                                            }
                                                        };
                                                        match action {
                                                            1 => {
                                                                cx.stop_propagation();
                                                                cx.notify();
                                                            }
                                                            2 => {
                                                                if let Some(item) = picked {
                                                                    cx.stop_propagation();
                                                                    v.apply_wiki_completion(
                                                                        &item, w, cx,
                                                                    );
                                                                }
                                                            }
                                                            _ => {}
                                                        }
                                                    },
                                                ))
                                                .child(
                                                    CodeEditor::new(&editor.body)
                                                        .h(relative(1.))
                                                        .disabled(busy)
                                                        .on_paste(move |item, w, cx| {
                                                            owner_paste_body
                                                                .update(cx, |v, cx| {
                                                                    v.handle_editor_paste(
                                                                        item, false, w, cx,
                                                                    )
                                                                })
                                                                .unwrap_or(false)
                                                        }),
                                                ),
                                        )
                                        .when_some(suggest_overlay, |col, pop| col.child(pop)),
                                )
                                .child(
                                    v_flex()
                                        .id("md-live-preview")
                                        .track_scroll(&desk.preview_scroll)
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .p_3()
                                        .gap_1p5()
                                        .overflow_y_scroll()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .bg(cx.theme().muted.opacity(0.18))
                                        .children(preview_blocks),
                                ),
                        ),
                )
            })
    }

    /// 安静单行阅读工具栏 + 默认折叠属性头 + 预编译 GFM AST 文档画布（零同步磁盘 I/O）。
    fn reader_panel(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let panel = shell::pane(cx);
        let Some(page) = desk.page() else {
            return panel
                .child(shell::toolbar(cx).child(shell::title("文档阅读")))
                .child(shell::empty(
                    "book-open",
                    "尚未选择文档",
                    "从左侧新建或选择本区需求、知识或脚本文档。",
                    cx,
                ));
        };
        let raw = page.raw.clone();
        let is_project = page.document.kind == Kind::Project;
        let is_script = page.document.format.is_script();
        let is_image = page.document.format.is_image();
        let writable = page.document.write_policy.is_writable();
        let ro_reason = (!writable).then(|| page.document.write_policy.reason_text().to_owned());
        let disk_path_cached = desk.selected_disk_path.clone();
        let disk_path = disk_path_cached
            .clone()
            .unwrap_or_else(|| page.path.clone());
        let name = if is_project {
            disk_path.display().to_string()
        } else {
            page.path.display().to_string()
        };
        let has_stashed_draft = desk.draft_buffers.contains_key(&page.document.key.id);
        let breadcrumb = strip_project_prefix(&page.path)
            .unwrap_or(&page.path)
            .display()
            .to_string();
        let can_back = !desk.back_stack.is_empty() && !self.busy();
        let can_fwd = !desk.forward_stack.is_empty() && !self.busy();
        let req_ctx = desk.owner_req_dir(page);
        let req_artifacts = req_ctx
            .as_ref()
            .and_then(|(rid, _)| desk.req_artifacts.get(rid));
        let owner_menu = cx.weak_entity();
        let vault_menu = desk.opened.vault.clone();
        let req_menu = req_ctx.clone();
        let page_title_menu = page.document.title.clone();
        let page_kind_menu = page.document.kind;
        let raw_menu = raw.clone();
        let name_menu = name.clone();
        let assigned_repos: Vec<String> = page
            .document
            .project
            .as_ref()
            .filter(|p| {
                p.workflow == gitspace_domain::documents::Workflow::Development
                    && desk.code.is_none()
                    && page.document.state.as_deref() != Some("done")
            })
            .map(|p| p.repositories.iter().map(|a| a.repo.clone()).collect())
            .unwrap_or_default();
        let parent_for_open = disk_path_cached
            .as_ref()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);

        let more_btn = Button::new("doc-reader-more")
            .xsmall()
            .ghost()
            .icon(shell::icon("more-horizontal").size(px(14.)))
            .tooltip("更多文档操作")
            .dropdown_menu(move |mut menu, _, _| {
                if writable && !is_project && matches!(page_kind_menu, Kind::Requirement) {
                    let o_prom = owner_menu.clone();
                    menu = menu.item(PopupMenuItem::new("沉淀为知识文档").on_click(
                        move |_, w, cx| {
                            let _ = o_prom.update(cx, |v, cx| v.begin_archive(w, cx));
                        },
                    ));
                }
                if let Some((rid, rdir)) = req_menu.clone() {
                    let o_sub = owner_menu.clone();
                    let r1 = rid.clone();
                    let d1 = rdir.clone();
                    let o_sql = owner_menu.clone();
                    let r2 = rid.clone();
                    let d2 = rdir;
                    let o_att = owner_menu.clone();
                    let v_att = vault_menu.clone();
                    let r3 = rid.clone();
                    let o_cp = owner_menu.clone();
                    let v_cp = vault_menu.clone();
                    let fb_title = page_title_menu.clone();
                    menu = menu
                        .separator()
                        .item(
                            PopupMenuItem::new("新增需求子文档").on_click(move |_, w, cx| {
                                let _ = o_sub.update(cx, |v, cx| {
                                    v.start_new_file_editor(
                                        EditorMode::Markdown,
                                        Kind::Knowledge,
                                        Some(d1.clone()),
                                        Some(r1.clone()),
                                        "md",
                                        w,
                                        cx,
                                    );
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new("新增需求脚本 (SQL)").on_click(move |_, w, cx| {
                                let _ = o_sql.update(cx, |v, cx| {
                                    v.start_new_file_editor(
                                        EditorMode::Script,
                                        Kind::Knowledge,
                                        Some(d2.clone()),
                                        Some(r2.clone()),
                                        "sql",
                                        w,
                                        cx,
                                    );
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new("附加原需求 / 图片").on_click(move |_, w, cx| {
                                let _ = o_att.update(cx, |v, cx| {
                                    v.open_attach_original_dialog(v_att.clone(), r3.clone(), w, cx);
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new("复制 Handoff 摘要").on_click(move |_, _, cx| {
                                let _ = o_cp.update(cx, |v, cx| {
                                    let text = match v_cp.read_requirement_handoff(&rid) {
                                        Ok(Some(raw)) => raw,
                                        Ok(None) => format!(
                                            "# {rid} · {fb_title}\n\n（尚未生成 handoff.md）\n"
                                        ),
                                        Err(e) => {
                                            v.error = Some(format!("读取 handoff.md 失败 · {e}"));
                                            cx.notify();
                                            return;
                                        }
                                    };
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    v.receipt = Some(format!("已复制 {rid} 的 Handoff 摘要"));
                                    cx.notify();
                                });
                            }),
                        );
                }
                if !assigned_repos.is_empty() {
                    menu = menu.separator();
                    for repo in &assigned_repos {
                        let o_repo = owner_menu.clone();
                        let repo_name = repo.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("关联源码 · {repo_name}")).on_click(
                                move |_, w, cx| {
                                    let _ = o_repo
                                        .update(cx, |v, cx| v.open_code(repo_name.clone(), w, cx));
                                },
                            ),
                        );
                    }
                }
                let raw_cp = raw_menu.clone();
                let name_cp = name_menu.clone();
                menu = menu
                    .separator()
                    .item(PopupMenuItem::new("含属性原文").on_click(move |_, w, cx| {
                        Self::show_raw(name_cp.clone(), raw_cp.clone(), w, cx);
                    }));
                if let Some(parent) = parent_for_open.clone() {
                    menu =
                        menu.item(PopupMenuItem::new("在访达中定位").on_click(move |_, _, _| {
                            if let Err(e) = gitspace_workspace::reveal_in_file_manager(&parent) {
                                eprintln!("[gitspace] 在文件管理器中定位失败 · {e}");
                            }
                        }));
                }
                menu
            });

        let draft_notice_bar = has_stashed_draft.then(|| {
            let t = cx.theme();
            let doc_id_resume = page.document.key.id.clone();
            let doc_id_drop = page.document.key.id.clone();
            h_flex()
                .w_full()
                .px_4()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(t.primary.opacity(0.35))
                .bg(t.primary.opacity(0.08))
                .child(
                    shell::icon("file-pen-line")
                        .size(px(12.))
                        .text_color(t.primary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(t.foreground)
                        .child("此文档有未保存的本地草稿（磁盘原文未被覆盖）。"),
                )
                .child(
                    Button::new("resume-doc-draft")
                        .xsmall()
                        .primary()
                        .label("继续编辑")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.resume_stashed_draft(&doc_id_resume, w, cx);
                        })),
                )
                .child(
                    Button::new("drop-doc-draft")
                        .xsmall()
                        .ghost()
                        .label("放弃草稿")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(d) = &mut v.desk {
                                d.draft_buffers.remove(&doc_id_drop);
                                if d.draft_buffers.is_empty() && d.editor.is_none() {
                                    d.autosave_task = None;
                                    d.autosave_status = None;
                                }
                            }
                            v.sync_drafts_to_disk_quiet(cx);
                            cx.notify();
                        })),
                )
        });
        let bar = shell::toolbar(cx)
            .child(
                shell::tool("doc-nav-back", "arrow-left", "后退")
                    .disabled(!can_back)
                    .on_click(cx.listener(|v, _, w, cx| v.go_back_document(w, cx))),
            )
            .child(
                shell::tool("doc-nav-fwd", "arrow-right", "前进")
                    .disabled(!can_fwd)
                    .on_click(cx.listener(|v, _, w, cx| v.go_forward_document(w, cx))),
            )
            .child(doc_badge(page, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(breadcrumb.clone()),
            )
            .when(!writable, |b| {
                b.child(shell::badge("只读", shell::Tone::Neutral, cx))
            })
            .when(!is_script && !is_image, |b| {
                b.child(self.view_mode_segment(
                    DocViewMode::Reading,
                    writable,
                    ro_reason.clone(),
                    cx,
                ))
            })
            .when(writable, |b| {
                b.child(
                    Button::new("edit-document")
                        .xsmall()
                        .primary()
                        .label("编辑")
                        .disabled(self.busy() || desk.frozen.is_some())
                        .on_click(cx.listener(|v, _, w, cx| v.start_editor(None, w, cx))),
                )
            })
            .child(more_btn);

        let health_count = page.document.health_warnings.len();
        let props_summary = {
            let t = cx.theme();
            let expanded = desk.properties_expanded;
            let mut bar_head = h_flex()
                .id("doc-props-toggle")
                .w_full()
                .px_4()
                .py_1()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(t.border.opacity(0.45))
                .bg(t.muted.opacity(0.12))
                .cursor_pointer()
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(d) = &mut v.desk {
                        d.properties_expanded = !d.properties_expanded;
                        cx.notify();
                    }
                }))
                .child(
                    shell::icon(if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    })
                    .size(px(11.))
                    .text_color(t.muted_foreground),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.muted_foreground)
                        .child(page.document.origin.label()),
                )
                .children(
                    page.document
                        .tags
                        .iter()
                        .take(if expanded { 0 } else { 4 })
                        .map(|tag| shell::badge(tag.clone(), shell::Tone::Primary, cx)),
                )
                .when(health_count > 0, |row| {
                    row.child(shell::badge(
                        format!("{health_count} 项提示"),
                        shell::Tone::Warning,
                        cx,
                    ))
                })
                .child(div().flex_1());
            if let Some(art) = req_artifacts {
                if art.has_handoff {
                    bar_head = bar_head.child(shell::badge(
                        format!("Handoff {}L", art.handoff_lines),
                        shell::Tone::Primary,
                        cx,
                    ));
                }
                if !art.assets.is_empty() {
                    bar_head = bar_head.child(shell::badge(
                        format!("{} 图", art.assets.len()),
                        shell::Tone::Neutral,
                        cx,
                    ));
                }
            }
            let mut wrap = v_flex().w_full().flex_shrink_0().child(bar_head);
            if expanded {
                let mut detail = v_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(t.border.opacity(0.55))
                    .bg(t.muted.opacity(0.18));
                let mut tag_row = h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .w(px(52.))
                            .text_xs()
                            .text_color(t.muted_foreground)
                            .child("标签"),
                    );
                if page.document.tags.is_empty() {
                    tag_row =
                        tag_row.child(div().text_xs().text_color(t.muted_foreground).child("无"));
                } else {
                    for tag in &page.document.tags {
                        tag_row =
                            tag_row.child(shell::badge(tag.clone(), shell::Tone::Primary, cx));
                    }
                }
                if writable && desk.frozen.is_none() {
                    let page_edit = page.clone();
                    let vault_edit = desk.opened.vault.clone();
                    let existing_tags = desk.available_tags.clone();
                    tag_row = tag_row.child(
                        Button::new("edit-doc-tags-btn")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("tag").size(px(11.)))
                            .label("编辑")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_tag_editor_dialog(
                                    page_edit.clone(),
                                    vault_edit.clone(),
                                    existing_tags.clone(),
                                    false,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                detail = detail.child(tag_row);
                if !page.document.aliases.is_empty() {
                    detail = detail.child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(52.))
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child("别名"),
                            )
                            .child(div().text_xs().child(page.document.aliases.join("、"))),
                    );
                }
                if let Some((req_id, _)) = &req_ctx {
                    let mut docs = desk.opened.shelf.library.requirement_docs(req_id);
                    if docs.len() > 1 {
                        // 优先将标准编号主文档（`00-`..`09-`）与当前打开文档排在前面，默认最多展示 8 枚避免铺满屏幕。
                        let active_id = page.document.key.id.as_str();
                        docs.sort_by_key(|sub| {
                            let is_active = sub.document.key.id == active_id;
                            let fname = sub.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                            let is_numbered =
                                fname.as_bytes().first().is_some_and(u8::is_ascii_digit)
                                    && fname.as_bytes().get(1).is_some_and(u8::is_ascii_digit);
                            (!is_numbered && !is_active, !is_active, fname.to_owned())
                        });
                        const MAX_CHIPS: usize = 8;
                        let total_docs = docs.len();
                        let expanded = desk.session_strip_expanded;
                        let hidden_n = total_docs.saturating_sub(MAX_CHIPS);
                        let shown_docs: Vec<_> = if expanded || hidden_n == 0 {
                            docs
                        } else {
                            docs.into_iter().take(MAX_CHIPS).collect()
                        };
                        let mut siblings =
                            h_flex().w_full().flex_wrap().gap_1().items_center().child(
                                div()
                                    .w(px(52.))
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child("会话文档"),
                            );
                        for (idx, sub) in shown_docs.into_iter().enumerate() {
                            let doc_id = sub.document.key.id.clone();
                            let active = doc_id == page.document.key.id;
                            let fname = sub
                                .path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(&sub.document.title)
                                .to_owned();
                            let mut btn = Button::new(("session-strip-doc", idx))
                                .xsmall()
                                .label(fname);
                            btn = if active { btn.primary() } else { btn.outline() };
                            siblings =
                                siblings.child(btn.on_click(cx.listener(move |v, _, w, cx| {
                                    v.select_page(&doc_id, w, cx);
                                })));
                        }
                        if hidden_n > 0 {
                            siblings = siblings.child(
                                Button::new("session-strip-toggle")
                                    .xsmall()
                                    .ghost()
                                    .label(if expanded {
                                        "收起".to_owned()
                                    } else {
                                        format!("+{hidden_n} 展开全部")
                                    })
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Some(d) = &mut v.desk {
                                            d.session_strip_expanded = !d.session_strip_expanded;
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                        detail = detail.child(siblings);
                    }
                }
                wrap = wrap.child(detail);
            }
            wrap
        };

        if is_image {
            let t = cx.theme();
            let is_svg = crate::preview::image_support::is_svg_path(&disk_path);
            let show_src = is_svg && desk.image_show_svg_source;
            let actual_size = desk.image_actual_size;
            let size_label = desk
                .selected_image_bytes
                .map(crate::preview::image_support::format_image_bytes);
            let open_file_path = disk_path_cached.clone();
            let reveal_file_path = disk_path_cached.clone();
            let img_bar = shell::toolbar(cx)
                .child(
                    shell::tool("doc-nav-back", "arrow-left", "后退")
                        .disabled(!can_back)
                        .on_click(cx.listener(|v, _, w, cx| v.go_back_document(w, cx))),
                )
                .child(
                    shell::tool("doc-nav-fwd", "arrow-right", "前进")
                        .disabled(!can_fwd)
                        .on_click(cx.listener(|v, _, w, cx| v.go_forward_document(w, cx))),
                )
                .child(doc_badge(page, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child(breadcrumb),
                )
                .child(shell::badge("只读", shell::Tone::Neutral, cx))
                .when_some(size_label, |row, sz| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .child(sz),
                    )
                })
                .when(!show_src, |row| {
                    row.child(
                        Button::new("doc-img-zoom")
                            .xsmall()
                            .outline()
                            .label(if actual_size {
                                "适应窗口"
                            } else {
                                "原始比例"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = &mut v.desk {
                                    d.image_actual_size = !d.image_actual_size;
                                    cx.notify();
                                }
                            })),
                    )
                })
                .when(is_svg && desk.selected_svg_source.is_some(), |row| {
                    row.child(
                        Button::new("doc-img-svg-toggle")
                            .xsmall()
                            .outline()
                            .label(if show_src {
                                "图片预览"
                            } else {
                                "SVG 源码"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = &mut v.desk {
                                    d.image_show_svg_source = !d.image_show_svg_source;
                                    cx.notify();
                                }
                            })),
                    )
                })
                .when_some(reveal_file_path, |row, p| {
                    row.child(
                        Button::new("doc-img-reveal")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("folder-open").size(px(12.)))
                            .tooltip("在访达中定位")
                            .on_click(move |_, _, _| {
                                if let Err(e) = gitspace_workspace::reveal_in_file_manager(&p) {
                                    eprintln!("[gitspace] 在文件管理器中定位失败 · {e}");
                                }
                            }),
                    )
                })
                .when_some(open_file_path, |row, p| {
                    row.child(
                        Button::new("doc-img-open")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("external-link").size(px(12.)))
                            .tooltip("默认应用打开")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_path_in_external(p.clone(), ".", None, None, false, cx);
                            })),
                    )
                });
            let body: AnyElement = if show_src && let Some(src) = desk.selected_svg_source.clone() {
                let full_src = SharedString::from(src.to_string());
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child("SVG 矢量源码（只读）"),
                            )
                            .child(
                                crate::shell::CopyButton::new("doc-svg-copy")
                                    .value(full_src.clone())
                                    .tooltip("复制 SVG 源码"),
                            ),
                    )
                    .child(
                        div()
                            .id("doc-svg-source-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_x_scroll()
                            .overflow_y_scroll()
                            .p_3()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.muted.opacity(0.35))
                            .font_family(t.mono_font_family.clone())
                            .text_xs()
                            .line_height(px(19.))
                            .whitespace_nowrap()
                            .child(full_src),
                    )
                    .into_any_element()
            } else if let Some(display_path) = desk.selected_image_preview.clone() {
                if actual_size {
                    div()
                        .id("doc-img-actual-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_x_scroll()
                        .overflow_y_scroll()
                        .p_5()
                        .child(
                            div()
                                .p_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(t.border)
                                .bg(t.background)
                                .child(img(display_path)),
                        )
                        .into_any_element()
                } else {
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .overflow_hidden()
                        .child(
                            div()
                                .max_w_full()
                                .max_h_full()
                                .p_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(t.border)
                                .bg(t.background)
                                .overflow_hidden()
                                .child(
                                    img(display_path)
                                        .max_w_full()
                                        .max_h_full()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                        .into_any_element()
                }
            } else {
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Spinner::new().small())
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.muted_foreground)
                            .child("正在准备图片预览…"),
                    )
                    .into_any_element()
            };
            return panel.child(img_bar).child(body);
        }

        if is_script {
            let key = (
                page.document.key.id.clone(),
                page.version.0.clone(),
                cx.theme().is_dark(),
            );
            let lines = desk.peek_script_lines(&key).unwrap_or_else(|| {
                let lang = Lang::from_path(&page.path);
                let dark = cx.theme().is_dark();
                Arc::new(
                    page.raw
                        .lines()
                        .map(|l| {
                            let hl = if lang != Lang::Plain {
                                crate::preview::git::syntax::highlight_line(lang, l, dark)
                            } else {
                                Vec::new()
                            };
                            (l.to_owned(), hl)
                        })
                        .collect(),
                )
            });
            return panel
                .child(bar)
                .when_some(draft_notice_bar, |p, b| p.child(b))
                .child(props_summary)
                .child(div().flex_1().min_h_0().p_4().child(render_script_viewer(
                    page,
                    &disk_path,
                    lines,
                    &desk.script_scroll,
                    cx,
                )));
        }

        let cache_key = (
            page.document.key.id.clone(),
            page.version.0.clone(),
            cx.theme().is_dark(),
        );
        let compiled = desk.peek_compiled(&cache_key).unwrap_or_else(|| {
            let offset = page
                .raw
                .get(..page.document.body_start)
                .map(|h| h.bytes().filter(|&b| b == b'\n').count())
                .unwrap_or(0);
            Arc::new(CompiledMarkdown::compile(
                page.body(),
                offset,
                cx.theme().is_dark(),
            ))
        });
        let owner_link = cx.weak_entity();
        let from_id = page.document.key.id.clone();
        let link_handler: LinkHandler = Rc::new(move |link, w, cx| {
            let from = from_id.clone();
            let _ = owner_link.update(cx, |v, cx| {
                v.follow_markdown_link(link, Some(from), false, w, cx);
            });
        });
        let owner_callout = cx.weak_entity();
        let callout_handler: CalloutToggleHandler = Rc::new(move |key, _, cx| {
            let _ = owner_callout.update(cx, |v, cx| {
                if let Some(d) = &mut v.desk {
                    if !d.toggled_callouts.remove(&key) {
                        d.toggled_callouts.insert(key);
                    }
                    cx.notify();
                }
            });
        });
        let preview_resolver = desk.link_preview_resolver(Some(page.path.clone()));
        let resolved_checker = desk.link_resolved_checker(Some(page.path.clone()));
        let img_resolver = desk.image_resolver(page.path.clone());
        let hooks = MarkdownRenderHooks {
            on_link: Some(&link_handler),
            link_preview: Some(&preview_resolver),
            link_resolved: Some(&resolved_checker),
            image_resolver: Some(&img_resolver),
            toggled_callouts: Some(&desk.toggled_callouts),
            on_toggle_callout: Some(&callout_handler),
            highlight_slug: desk.highlight_slug.as_deref(),
        };
        let block_count = compiled.doc.blocks.len();
        let body_el = if block_count > 80 {
            let list_state =
                desk.ensure_body_list_state(&page.document.key.id, &page.version.0, block_count);
            let id_prefix = format!("doc-md-{}", page.document.key.id);
            let compiled_arc = Arc::clone(&compiled);
            let link_handler_l = link_handler.clone();
            let callout_handler_l = callout_handler.clone();
            let from_path_l = page.path.clone();
            let toggled_l = desk.toggled_callouts.clone();
            let highlight_l = desk.highlight_slug.clone();
            let link_resolver_l = desk.link_preview_resolver(Some(from_path_l.clone()));
            let resolved_chk_l = desk.link_resolved_checker(Some(from_path_l.clone()));
            let img_resolver_l = desk.image_resolver(from_path_l);
            gpui_kit::list(list_state, move |ix, _, cx| {
                let hooks_l = MarkdownRenderHooks {
                    on_link: Some(&link_handler_l),
                    link_preview: Some(&link_resolver_l),
                    link_resolved: Some(&resolved_chk_l),
                    image_resolver: Some(&img_resolver_l),
                    toggled_callouts: Some(&toggled_l),
                    on_toggle_callout: Some(&callout_handler_l),
                    highlight_slug: highlight_l.as_deref(),
                };
                div()
                    .w_full()
                    .pb_1p5()
                    .child(render_compiled_block_at(
                        &id_prefix,
                        &compiled_arc,
                        ix,
                        &hooks_l,
                        cx,
                    ))
                    .into_any_element()
            })
            .flex_1()
            .min_h_0()
            .p_5()
            .into_any_element()
        } else {
            let blocks = render_compiled_blocks(
                &format!("doc-md-{}", page.document.key.id),
                &compiled,
                &hooks,
                cx,
            );
            v_flex()
                .id(SharedString::from(format!("body-{}", page.document.key.id)))
                .track_scroll(&desk.body_scroll)
                .flex_1()
                .min_h_0()
                .p_5()
                .gap_1p5()
                .overflow_y_scroll()
                .children(blocks)
                .into_any_element()
        };
        panel
            .child(bar)
            .when_some(draft_notice_bar, |p, b| p.child(b))
            .child(props_summary)
            .child(body_el)
    }

    /// 三栏保持独立滚动，窄屏沿用共享停靠规则。
    pub(in crate::preview) fn document_body(
        &self,
        desk: &Desk,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let center = match &desk.editor {
            Some(editor) => self.editor_panel(desk, editor, cx),
            None => self.reader_panel(desk, cx),
        };
        if let Some(p) = &desk.code {
            return h_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .gap_2()
                .child(self.code_tree(p, cx))
                .child(self.code_panel(p, cx))
                .when(self.docked(window), |body| body.child(center))
                .into_any_element();
        }
        let docked = self.docked(window);
        let group = h_resizable("document-columns")
            .with_state(&desk.panes)
            .child(
                resizable_panel()
                    .visible(desk.sidebar_visible)
                    .size(px(248.))
                    .flex_grow_0()
                    .size_range(px(200.)..px(420.))
                    .child(self.document_list(desk, cx)),
            )
            .child(
                resizable_panel()
                    .size_range(px(340.)..Pixels::MAX)
                    .child(center),
            )
            .child(
                resizable_panel()
                    .visible(docked)
                    .size(px(278.))
                    .flex_grow_0()
                    .size_range(px(220.)..px(480.))
                    .child(self.document_inspector(desk, cx)),
            );
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(group)
            .into_any_element()
    }

    /// 原文查看器和冲突查看器都提供逐版完整复制。
    /// 打开「附加原始需求与图片」弹窗，安全归档至 `<req_dir>/原始需求.md` 与 `assets/`。
    pub(in crate::preview) fn open_attach_original_dialog(
        &self,
        vault: LocalVault,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.ticket;
        let text_in = cx.new(|cx| {
            gpui_kit::component::input::TextareaState::new(w, cx)
                .rows(5)
                .placeholder("粘贴用户提交的原始需求文本（只追加不覆盖）")
        });
        let img_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("可选：图片绝对路径（png/jpg/jpeg/webp/gif），多张用英文逗号分隔")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (o_pick, o_save) = (owner.clone(), owner.clone());
            let (ti, ii, pick_in) = (text_in.clone(), img_in.clone(), img_in.clone());
            let v_save = vault.clone();
            let rid = req_id.clone();
            dialog
                .title(format!("附加原始需求 / 图片 · {req_id}"))
                .description("图片会校验格式与非符号链接后拷贝到需求 assets/ 目录。")
                .width(px(560.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(div().text_xs().child("原始需求文本"))
                        .child(gpui_kit::component::input::Textarea::new(&text_in).h(px(120.)))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(div().text_xs().child("图片附件路径"))
                                        .child(Input::new(&img_in).small()),
                                )
                                .child(
                                    Button::new("attach-orig-pick")
                                        .small()
                                        .outline()
                                        .label("选取图片…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pick_in.clone();
                                            let _ = o_pick.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    true,
                                                    false,
                                                    "选择需求截图",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("attach-orig-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("attach-orig-save")
                                .small()
                                .primary()
                                .label("追加保存")
                                .on_click(move |_, w, cx| {
                                    let txt = ti.read(cx).value().to_string();
                                    let imgs: Vec<PathBuf> = ii
                                        .read(cx)
                                        .value()
                                        .split(',')
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(PathBuf::from)
                                        .collect();
                                    w.close_dialog(cx);
                                    let v_bg = v_save.clone();
                                    let rid_bg = rid.clone();
                                    let rid_rm = rid.clone();
                                    let o_bg = o_save.clone();
                                    let task = cx.background_spawn(async move {
                                        v_bg.append_original_requirement(
                                            &rid_bg,
                                            (!txt.trim().is_empty()).then_some(txt.as_str()),
                                            &imgs,
                                        )
                                    });
                                    let win_handle = w.window_handle();
                                    let expected_ws_attach = v_save.workspace();
                                    cx.spawn(async move |cx| {
                                        let res = task.await;
                                        let _ = win_handle.update(cx, |_, w, cx| {
                                            let _ = o_bg.update(cx, |v, cx| {
                                                if v.ticket != ticket
                                                    || v.workspace_key() != Some(expected_ws_attach)
                                                {
                                                    return;
                                                }
                                                match res {
                                                    Ok((_, saved)) => {
                                                        v.error = None;
                                                        v.receipt = Some(format!(
                                                            "已追加原始需求（附 {} 张图片）",
                                                            saved.len()
                                                        ));
                                                        if let Some(d) = &mut v.desk {
                                                            d.req_artifacts.remove(&rid_rm);
                                                        }
                                                        v.refresh_documents(true, false, w, cx);
                                                        if v.board.is_some() {
                                                            v.read_work(false, w, cx);
                                                        }
                                                    }
                                                    Err(e) => {
                                                        v.error =
                                                            Some(format!("追加原始需求失败 · {e}"));
                                                    }
                                                }
                                                cx.notify();
                                            });
                                        });
                                    })
                                    .detach();
                                }),
                        ),
                )
        });
    }

    pub(super) fn show_raw(name: String, raw: Arc<str>, window: &mut Window, cx: &mut App) {
        let text = SharedString::from(raw.to_string());
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .w(px(700.))
                .title("文档原文 · 只读")
                .child(
                    h_flex()
                        .child(shell::text("original-path", name.clone()))
                        .child(
                            shell::CopyButton::new("copy-original")
                                .value(text.clone())
                                .tooltip("复制全文"),
                        ),
                )
                .child(
                    div()
                        .id("raw-text")
                        .w_full()
                        .min_w_0()
                        .max_h(px(300.))
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .whitespace_normal()
                        .child(text.clone()),
                )
        });
    }

    /// 源码与文档共用三版查看器。
    pub(super) fn show_versions(conflict: &Conflict, window: &mut Window, cx: &mut App) {
        let versions = [
            (
                "打开版",
                (!conflict.opened.is_empty()).then(|| conflict.opened.clone()),
            ),
            ("本地版", Some(conflict.local.clone())),
            ("磁盘版", conflict.disk.clone()),
        ];
        window.open_dialog(cx, move |dialog, _, cx| {
            let mut columns = h_flex().items_start().gap_2();
            for (i, (name, raw)) in versions.iter().enumerate() {
                let mut column = v_flex().flex_1().min_w_0().gap_2();
                if let Some(raw) = raw {
                    let text = SharedString::from(raw.to_string());
                    column = column
                        .child(
                            shell::toolbar(cx).child(shell::title(*name)).child(
                                shell::CopyButton::new(("conflict-copy", i))
                                    .value(text.clone())
                                    .tooltip("复制此版"),
                            ),
                        )
                        .child(
                            div()
                                .id(("version", i))
                                .w_full()
                                .min_w_0()
                                .max_h(px(280.))
                                .overflow_y_scroll()
                                .overflow_x_hidden()
                                .whitespace_normal()
                                .child(text),
                        );
                } else {
                    column = column
                        .child(shell::toolbar(cx).child(shell::title(*name)))
                        .child("文件不存在");
                }
                columns = columns.child(column);
            }
            dialog
                .w(px(760.))
                .title("版本冲突 · 尚未写入")
                .child(columns)
        });
    }
}
