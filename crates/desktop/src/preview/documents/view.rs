//! 文档栏、正文和可停靠的本区关系。复用工作区的标题栏、列表行、空态与反馈。

use super::*;
use crate::preview::{
    git::syntax::{Lang, highlight_line},
    settings::SettingsSection,
};
use gitspace_domain::documents::{ProjectRole, project_role};
use gpui_kit::component::{
    input::{Input, Textarea},
    tooltip::Tooltip,
};

/// 同一文档类型在列表、编辑器和新建菜单使用相同的短名称。
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Requirement => "需求",
        Kind::Knowledge => "知识",
        Kind::Project => "项目",
    }
}

/// 按文档格式与类型返回语义徽章（脚本文档显示扩展名徽章）。
fn doc_badge(page: &Page, cx: &App) -> Div {
    if !page.document.format.is_markdown() {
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

/// 渲染只读脚本文档的带行号词法高亮代码块。
fn render_script_viewer(page: &Page, disk_path: &Path, cx: &App) -> Div {
    let lang = Lang::from_path(&page.path);
    let dark = cx.theme().is_dark();
    let lines: Vec<&str> = page.raw.lines().collect();
    let gutter_w = px(((lines.len().max(1).to_string().len() as f32) * 8.0 + 18.0).max(36.0));
    let mut code = v_flex().w_full().py_1();
    for (idx, line) in lines.iter().enumerate() {
        let text = (*line).to_owned();
        let hl = highlight_line(lang, &text, dark);
        let styled = if hl.is_empty() {
            StyledText::new(text)
        } else {
            StyledText::new(text).with_highlights(hl)
        };
        code = code.child(
            h_flex()
                .w_full()
                .items_start()
                .px_2()
                .py(px(1.))
                .child(
                    div()
                        .w(gutter_w)
                        .flex_shrink_0()
                        .pr_2()
                        .text_right()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .text_color(cx.theme().muted_foreground.opacity(0.65))
                        .child(format!("{}", idx + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .child(styled),
                ),
        );
    }
    let full_text = SharedString::from(page.raw.to_string());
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
                                .child(format!("{} 行", lines.len())),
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
        .child(
            div()
                .id(SharedString::from(format!(
                    "script-code-{}",
                    page.document.key.id
                )))
                .w_full()
                .overflow_x_scroll()
                .child(code),
        )
}

impl WorkspacePreview {
    /// 跳转本区引用时记录历史、解除不匹配的过滤，展开祖先目录并定位对应的虚拟列表行。
    fn select_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing() {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        let Some(target) = desk.opened.shelf.library.pages.get(id).cloned() else {
            return;
        };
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
        desk.unfold_ancestors(id, cx);
        if let Some(pos) = desk.doc_row_index(id) {
            desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
        }
        window.focus(&self.focus, cx);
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
                    .is_some_and(|p| p.document.kind != Kind::Project) =>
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
            .disabled(self.busy() || self.editing() || desk.frozen.is_some())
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
        let tree_mode = desk.tree_mode;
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
            filter_bar = filter_bar.child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .child(shell::tag_filter_inline(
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
                    )),
            );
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
                            if tree_mode { "list" } else { "list-tree" },
                            if tree_mode {
                                "切换为平铺列表"
                            } else {
                                "切换为目录树"
                            },
                        )
                        .disabled(disabled)
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(desk) = &mut view.desk {
                                desk.tree_mode = !desk.tree_mode;
                                desk.rebuild_tree(cx);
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
                        .disabled(self.editing())
                        .prefix(shell::icon("search")),
                ),
            )
            .child(filter_bar);
        if desk.editor.is_some() || desk.opened.drafts.present() {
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
        if desk.tree_rows.is_empty() {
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
                                    if view.editing() || searching {
                                        row = row.opacity(if view.editing() { 0.6 } else { 0.9 });
                                    } else {
                                        row = row.on_click(cx.listener(move |view, _, _, cx| {
                                            if let Some(desk) = &mut view.desk {
                                                desk.toggle_folder(key.clone(), cx);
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
                                    let pad = if desk.tree_mode {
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
                                            .children(page.document.tags.iter().take(2).map(
                                                |tag| {
                                                    div()
                                                        .flex_shrink_0()
                                                        .max_w(px(58.))
                                                        .truncate()
                                                        .px_1()
                                                        .h((crate::themes::type_scale(cx).micro + px(6.)).max(px(16.)))
                                                        .line_height((crate::themes::type_scale(cx).micro + px(6.)).max(px(16.)))
                                                        .rounded(px(4.))
                                                        .bg(cx.theme().primary.opacity(0.11))
                                                        .text_size(crate::themes::type_scale(cx).micro)
                                                        .text_color(cx.theme().primary)
                                                        .child(tag.clone())
                                                },
                                            ))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(tip.clone()).build(window, cx)
                                            })
                                            .when(view.editing(), |row| {
                                                row.opacity(0.6).cursor_default()
                                            })
                                            .when(!view.editing(), |row| {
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
        let skipped_large = desk.opened.shelf.skipped_large;
        let reused_cached = desk.opened.shelf.reused_cached;
        let footer_label = if desk.frozen.is_some() {
            "快照已冻结".to_owned()
        } else if desk.opened.shelf.warning.is_some() || desk.fallback {
            "原文查询".to_owned()
        } else if skipped_large > 0 {
            format!("本区全文 · 已跳过 {skipped_large} 个超大或二进制文件")
        } else if reused_cached > 0 {
            format!("本区全文 · 复用 {reused_cached} 篇未改缓存")
        } else {
            "本区全文".to_owned()
        };
        list.child(
            shell::footer_bar(cx)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(footer_label),
                )
                .child(
                    Button::new("rebuild")
                        .small()
                        .ghost()
                        .label("重建索引")
                        .disabled(disabled || !issues.is_empty())
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.refresh_documents(true, true, window, cx)
                        })),
                ),
        )
    }

    /// 编辑面板：支持原生需求/知识表单、YAML 原文、会话子文档及脚本文件直编。
    fn editor_panel(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let new = editor.before.is_none();
        let is_script = editor.mode == EditorMode::Script;
        let is_subdoc = new && editor.target_dir.is_some() && !is_script;
        let verb = if new { "新建" } else { "编辑" };
        let heading = if is_script {
            format!("{verb}脚本")
        } else if is_subdoc {
            format!("{verb}子文档")
        } else {
            format!("{verb}{}", label(editor.kind))
        };
        let busy = self.busy();
        let show_code_only = is_script || editor.yaml;
        shell::pane(cx)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(heading))
                    .when(!new && !is_script, |bar| {
                        bar.child(
                            Button::new("raw-toggle")
                                .small()
                                .outline()
                                .label(if editor.yaml { "表单" } else { "YAML" })
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|view, _, w, cx| view.change_markup(false, w, cx)),
                                ),
                        )
                    })
                    .when(
                        editor.conflict.as_ref().is_some_and(|c| c.disk.is_some()),
                        |bar| {
                            bar.child(
                                Button::new("combine")
                                    .small()
                                    .outline()
                                    .label("合并建议")
                                    .disabled(busy)
                                    .on_click(cx.listener(|view, _, w, cx| {
                                        view.change_markup(true, w, cx)
                                    })),
                            )
                        },
                    )
                    .when(editor.conflict.is_some(), |bar| {
                        bar.child(
                            Button::new("conflict")
                                .small()
                                .outline()
                                .label("核对三版")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.show_conflict(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("discard")
                            .small()
                            .ghost()
                            .label("放弃草稿")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|view, _, window, cx| view.discard_editor(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("save-document")
                            .small()
                            .primary()
                            .label("保存")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|view, _, window, cx| view.save_editor(window, cx)),
                            ),
                    ),
            )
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
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(CodeEditor::new(&editor.raw).h(relative(1.)).disabled(busy)),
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
                                            .child("业务标签"),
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
                                .child(div().flex_1().min_w_0().h_full().child(
                                    Textarea::new(&editor.body).h(relative(1.)).disabled(busy),
                                ))
                                .child(
                                    v_flex()
                                        .id("md-live-preview")
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .p_3()
                                        .overflow_y_scroll()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .bg(cx.theme().muted.opacity(0.18))
                                        .child(render_markdown_preview(
                                            &editor.body.read(cx).value(),
                                            cx,
                                        )),
                                ),
                        ),
                )
            })
    }

    /// 阅读器：支持后退/前进历史、会话目录导航条、可点击 Markdown 链接与高亮脚本预览。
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
        let is_script = !page.document.format.is_markdown();
        let disk_path = desk.opened.vault.disk_path(page);
        let name = if is_project {
            disk_path.display().to_string()
        } else {
            page.path.display().to_string()
        };
        let can_back = !desk.back_stack.is_empty() && !self.busy();
        let can_fwd = !desk.forward_stack.is_empty() && !self.busy();
        let mut bar = shell::toolbar(cx)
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
            .child(shell::title(page.document.title.clone()))
            .child(
                Button::new("original")
                    .small()
                    .ghost()
                    .label("含属性原文")
                    .on_click(move |_, window, cx| {
                        Self::show_raw(name.clone(), raw.clone(), window, cx)
                    }),
            );
        if (is_project || is_script)
            && let Some(parent) = disk_path.parent().map(Path::to_path_buf)
        {
            let repo_rel = self.repo_rel_for_dir(&parent);
            bar = bar.child(self.open_menu_button(
                "open-project-doc-dir",
                parent,
                repo_rel,
                None,
                false,
                cx,
            ));
        }
        if !is_project {
            bar = bar
                .when(
                    page.document.kind == Kind::Requirement && desk.code.is_none(),
                    |bar| {
                        bar.child(
                            Button::new("archive")
                                .small()
                                .ghost()
                                .label("归档知识")
                                .disabled(self.busy() || desk.frozen.is_some())
                                .on_click(cx.listener(|v, _, w, cx| v.begin_archive(w, cx))),
                        )
                    },
                )
                .child(
                    Button::new("edit-document")
                        .small()
                        .outline()
                        .label("编辑")
                        .disabled(
                            self.busy()
                                || desk.frozen.is_some()
                                || page.document.state.as_deref() == Some("done"),
                        )
                        .on_click(
                            cx.listener(|view, _, window, cx| view.start_editor(None, window, cx)),
                        ),
                );
        }
        let req_artifacts = desk.owner_req_dir(page).map(|(req_id, req_dir)| {
            let abs_dir = desk.opened.vault.root().join(&req_dir);
            gitspace_workspace::inspect_requirement_dir_artifacts(&req_id, &abs_dir)
        });
        let session_strip = desk.owner_req_dir(page).map(|(req_id, req_dir)| {
            let docs = desk.opened.shelf.library.requirement_docs(&req_id);
            let req_id_md = req_id.clone();
            let req_dir_md = req_dir.clone();
            let req_id_sql = req_id.clone();
            let req_dir_sql = req_dir;
            let req_id_copy = req_id.clone();
            let req_id_orig = req_id.clone();
            let req_id_know = req_id.clone();
            let vault_copy = desk.opened.vault.clone();
            let vault_orig = desk.opened.vault.clone();
            let vault_know = desk.opened.vault.clone();
            let art_ref = req_artifacts.as_ref();
            let handoff_badge = art_ref
                .filter(|a| a.has_handoff)
                .map(|a| format!("Handoff {}L", a.handoff_lines));
            let orig_badge = art_ref.is_some_and(|a| a.has_original);
            let asset_count = art_ref.map(|a| a.assets.len()).unwrap_or(0);
            let mut strip = h_flex()
                .id("session-docs-strip")
                .px_3()
                .py_1p5()
                .gap_1p5()
                .items_center()
                .overflow_x_scroll()
                .flex_shrink_0()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.2))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("会话目录文档"),
                )
                .when(orig_badge, |s| {
                    s.child(shell::badge("原始需求", shell::Tone::Success, cx))
                })
                .when_some(handoff_badge, |s, lbl| {
                    s.child(shell::badge(lbl, shell::Tone::Primary, cx))
                })
                .when(asset_count > 0, |s| {
                    s.child(shell::badge(
                        format!("{asset_count} 图"),
                        shell::Tone::Neutral,
                        cx,
                    ))
                });
            for (idx, sub) in docs.into_iter().enumerate() {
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
                    .icon(shell::icon(shell::file_icon(&sub.path)).size(px(11.)))
                    .label(fname);
                btn = if active { btn.primary() } else { btn.outline() };
                strip = strip.child(btn.on_click(cx.listener(move |v, _, w, cx| {
                    v.select_page(&doc_id, w, cx);
                })));
            }
            let fallback_title = page.document.title.clone();
            strip
                .child(
                    Button::new("session-strip-add-md")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("file-plus").size(px(11.)))
                        .label("+ 子文档")
                        .disabled(self.busy() || desk.frozen.is_some())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.start_new_file_editor(
                                EditorMode::Markdown,
                                Kind::Knowledge,
                                Some(req_dir_md.clone()),
                                Some(req_id_md.clone()),
                                "md",
                                w,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("session-strip-add-sql")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("file-code").size(px(11.)))
                        .label("+ 脚本")
                        .disabled(self.busy() || desk.frozen.is_some())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.start_new_file_editor(
                                EditorMode::Script,
                                Kind::Knowledge,
                                Some(req_dir_sql.clone()),
                                Some(req_id_sql.clone()),
                                "sql",
                                w,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("session-strip-copy-handoff")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("copy").size(px(11.)))
                        .label("复制 Handoff")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let text = match vault_copy.read_requirement_handoff(&req_id_copy) {
                                Ok(Some(raw)) => raw,
                                Ok(None) => format!(
                                    "# {req_id_copy} · {fallback_title}\n\n（尚未生成 handoff.md，可经 MCP `requirement_handoff_compact` 压缩写入。）\n"
                                ),
                                Err(e) => {
                                    v.error = Some(format!("读取 handoff.md 失败 · {e}"));
                                    cx.notify();
                                    return;
                                }
                            };
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            v.receipt = Some(format!("已复制 {req_id_copy} 的 Handoff 摘要"));
                            v.error = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("session-strip-attach-orig")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("paperclip").size(px(11.)))
                        .label("附加原需求/图片")
                        .disabled(self.busy() || desk.frozen.is_some())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_attach_original_dialog(
                                vault_orig.clone(),
                                req_id_orig.clone(),
                                w,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("session-strip-promote")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("bookmark-plus").size(px(11.)))
                        .label("晋升为知识")
                        .disabled(self.busy() || desk.frozen.is_some())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_promote_knowledge_dialog(
                                vault_know.clone(),
                                req_id_know.clone(),
                                w,
                                cx,
                            );
                        })),
                )
        });
        let content = if is_script {
            render_script_viewer(page, &disk_path, cx)
        } else {
            let owner = cx.weak_entity();
            let from_id = page.document.key.id.clone();
            let link_handler: LinkHandler = Rc::new(move |link, w, cx| {
                let from = from_id.clone();
                let _ = owner.update(cx, |v, cx| {
                    v.follow_markdown_link(link, Some(from), false, w, cx);
                });
            });
            div()
                .w_full()
                .max_w(px(900.))
                .child(render_markdown_interactive(
                    &format!("doc-md-{}", page.document.key.id),
                    page.body(),
                    link_handler,
                    cx,
                ))
        };
        let assets_strip: Option<AnyElement> =
            req_artifacts.filter(|a| !a.assets.is_empty()).map(|art| {
                let t = cx.theme();
                let base_dir = art.req_dir.join("assets");
                let count = art.assets.len();
                let thumbs = art
                    .assets
                    .into_iter()
                    .take(12)
                    .enumerate()
                    .map(|(idx, fname)| {
                        let full_path = base_dir.join(&fname);
                        v_flex()
                            .id(("req-asset-thumb", idx))
                            .w(px(148.))
                            .gap_1()
                            .p_1p5()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.muted.opacity(0.2))
                            .child(
                                img(full_path)
                                    .w(px(136.))
                                    .h(px(86.))
                                    .rounded(px(5.))
                                    .object_fit(ObjectFit::Cover),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(t.muted_foreground)
                                    .child(fname),
                            )
                    });
                v_flex()
                    .w_full()
                    .max_w(px(900.))
                    .mt_4()
                    .pt_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(t.border.opacity(0.7))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(shell::icon("image").size(px(13.)).text_color(t.primary))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("需求截图附件 ({count})")),
                            ),
                    )
                    .child(h_flex().w_full().gap_2().flex_wrap().children(thumbs))
                    .into_any_element()
            });
        let tag_strip: Option<AnyElement> = (!is_script).then(|| {
            let is_sealed_managed = page.document.project.as_ref().is_some_and(|proj| {
                page.document.state.as_deref() == Some("done") || proj.closure.is_some()
            });
            let can_edit_tags = !is_project && !is_sealed_managed && desk.frozen.is_none();
            let page_edit = page.clone();
            let vault_edit = desk.opened.vault.clone();
            let existing_tags = desk.available_tags.clone();
            let mut row = h_flex()
                .w_full()
                .flex_wrap()
                .px_4()
                .py_1p5()
                .gap_1p5()
                .items_center()
                .flex_shrink_0()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("业务标签："),
                );
            if page.document.tags.is_empty() {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("未标记"),
                );
            } else {
                for tag in &page.document.tags {
                    row = row.child(shell::badge(tag.clone(), shell::Tone::Primary, cx));
                }
            }
            if can_edit_tags {
                row = row.child(
                    Button::new("edit-doc-tags-btn")
                        .xsmall()
                        .ghost()
                        .disabled(self.busy())
                        .icon(shell::icon("tag").size(px(12.)))
                        .label(if page.document.tags.is_empty() {
                            "添加标签"
                        } else {
                            "编辑标签"
                        })
                        .tooltip("将业务标签写入本 Markdown 文档的 YAML Frontmatter (tags)")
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
            row.into_any_element()
        });
        panel
            .child(bar)
            .when_some(session_strip, |p, s| p.child(s))
            .when_some(tag_strip, |p, s| p.child(s))
            .when_some(
                page.document.project.as_ref().filter(|p| {
                    p.workflow == gitspace_domain::documents::Workflow::Development
                        && desk.code.is_none()
                        && page.document.state.as_deref() != Some("done")
                }),
                |panel, project| {
                    let mut bar = h_flex()
                        .id("assigned-code")
                        .p_1()
                        .gap_1()
                        .overflow_x_scroll()
                        .flex_shrink_0();
                    for (i, a) in project.repositories.iter().enumerate() {
                        let repo = a.repo.clone();
                        bar =
                            bar.child(
                                Button::new(("open-code", i))
                                    .small()
                                    .outline()
                                    .label(format!("源码 · {repo}"))
                                    .disabled(self.busy() || desk.frozen.is_some())
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_code(repo.clone(), w, cx)
                                    })),
                            );
                    }
                    panel.child(bar)
                },
            )
            .child(
                div()
                    .id(SharedString::from(format!("body-{}", page.document.key.id)))
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .overflow_y_scroll()
                    .child(content)
                    .when_some(assets_strip, |d, strip| d.child(strip)),
            )
    }

    /// 详情按当前快照解析所属需求、正向/反向引用及未解析引用。
    fn document_details(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let library = &desk.opened.shelf.library;
        let layout = desk.opened.vault.layout();
        let current = desk
            .page()
            .filter(|_| desk.editor.as_ref().is_none_or(|e| e.before.is_some()));
        let mut data = v_flex()
            .id("doc-details")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_2()
            .gap_1();
        if let Some(page) = current {
            if let Some((extra_id, _)) = parse_extra_path(&page.path) {
                let cfg = layout.extra_dir(extra_id);
                let label = cfg.map(|d| d.label.as_str()).unwrap_or(extra_id);
                let mode = if cfg.is_some_and(|d| d.writable) {
                    "可编辑"
                } else {
                    "只读"
                };
                let disk = desk.opened.vault.disk_path(page);
                data = data
                    .child(shell::field(
                        0,
                        "来源",
                        format!("额外目录 · {label}（{mode}）"),
                        cx,
                    ))
                    .child(shell::field(1, "实际路径", disk.display().to_string(), cx));
            } else if page.document.kind == Kind::Project {
                let disk = desk.opened.vault.disk_path(page);
                data = data
                    .child(shell::field(
                        0,
                        "来源",
                        "项目文档 · 工作区自动识别（只读）".into(),
                        cx,
                    ))
                    .child(shell::field(1, "实际路径", disk.display().to_string(), cx));
            } else {
                data = data
                    .child(shell::field(
                        0,
                        "文档根",
                        desk.opened.vault.root().display().to_string(),
                        cx,
                    ))
                    .child(shell::field(
                        1,
                        "工作区",
                        library.workspace.0.to_string(),
                        cx,
                    ));
            }
            let key = &page.document.key;
            let rel_path = strip_project_prefix(&page.path)
                .unwrap_or(&page.path)
                .display()
                .to_string();
            data = data
                .child(shell::field(2, "文档 ID", key.id.clone(), cx))
                .child(shell::field(3, "相对路径", rel_path, cx))
                .child(shell::field(4, "Obsidian 双链", page.wiki(), cx));
            if let (Some(state), Some(round)) = (&page.document.state, page.document.round) {
                data = data.child(shell::field(
                    5,
                    "原文声明",
                    format!("{state} · 第 {round} 轮"),
                    cx,
                ));
            }
            if let Some(req_id) = page.document.owner_requirement.clone() {
                let owner_title = library
                    .pages
                    .get(&req_id)
                    .map(|p| format!("{req_id} · {}", p.document.title))
                    .unwrap_or_else(|| req_id.clone());
                let owner_tip = format!("跳转至所属需求 · {owner_title}");
                data = data
                    .child(shell::section_header("所属需求", None, cx))
                    .child(
                        shell::row(
                            SharedString::from(format!("doc-owner-{}-{}", key.id, req_id)),
                            false,
                            false,
                            cx,
                        )
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            shell::icon("folder-open")
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .child(owner_title),
                        )
                        .tooltip(move |w, cx| Tooltip::new(owner_tip.clone()).build(w, cx))
                        .when(!self.editing(), |row| {
                            row.on_click(cx.listener(move |view, _, window, cx| {
                                view.select_page(&req_id, window, cx)
                            }))
                        }),
                    );
            }
            for (back, title) in [(false, "链接"), (true, "反链")] {
                let links = library.links(key, back);
                data = data.child(shell::section_header(title, Some(links.len()), cx));
                for id in links {
                    let Some(target) = library.pages.get(&id) else {
                        continue;
                    };
                    let row_el_id = SharedString::from(format!(
                        "doc-link-{}-{}-{}",
                        key.id,
                        if back { "in" } else { "out" },
                        id
                    ));
                    let tip = format!(
                        "{} · {}",
                        target.document.title,
                        strip_project_prefix(&target.path)
                            .unwrap_or(&target.path)
                            .display()
                    );
                    let arrow_icon = if back {
                        "corner-down-right"
                    } else {
                        "arrow-up-right"
                    };
                    data = data.child(
                        shell::row(row_el_id, false, false, cx)
                            .flex_shrink_0()
                            .gap_1p5()
                            .child(
                                shell::icon(arrow_icon)
                                    .size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(doc_badge(target, cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_xs()
                                    .child(target.document.title.clone()),
                            )
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .when(self.editing(), |row| row.cursor_default())
                            .when(!self.editing(), |row| {
                                row.on_click(cx.listener(move |view, _, window, cx| {
                                    view.select_page(&id, window, cx)
                                }))
                            }),
                    );
                }
            }
            let unresolved = library.unresolved_links(key);
            if !unresolved.is_empty() {
                data = data.child(shell::section_header(
                    "未解析引用",
                    Some(unresolved.len()),
                    cx,
                ));
                for (i, raw_target) in unresolved.into_iter().enumerate() {
                    let tip = format!("未在当前文档库找到匹配文档 · {raw_target}");
                    data = data.child(
                        h_flex()
                            .id(SharedString::from(format!("doc-unresolved-{}-{i}", key.id)))
                            .px_2p5()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                shell::icon("unlink")
                                    .size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(cx.theme().warning),
                            )
                            .child(div().min_w_0().flex_1().truncate().child(raw_target))
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)),
                    );
                }
            }
        } else {
            data = data
                .child(shell::field(
                    0,
                    "文档根",
                    desk.opened.vault.root().display().to_string(),
                    cx,
                ))
                .child(shell::field(
                    1,
                    "工作区",
                    library.workspace.0.to_string(),
                    cx,
                ));
        }
        shell::pane(cx)
            .child(shell::toolbar(cx).child(shell::title("属性与关系")))
            .child(data)
    }

    /// 三栏保持独立滚动，窄屏沿用共享停靠规则。
    pub(in crate::preview) fn document_body(
        &self,
        desk: &Desk,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let center = match &desk.editor {
            Some(editor) => self.editor_panel(editor, cx),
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
                    .size(px(262.))
                    .flex_grow_0()
                    .size_range(px(210.)..px(460.))
                    .child(self.document_details(desk, cx)),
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
            TextareaState::new(w, cx)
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
                        .child(Textarea::new(&text_in).h(px(120.)))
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
                                    let o_bg = o_save.clone();
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    std::thread::spawn(move || {
                                        let res = v_bg.append_original_requirement(
                                            &rid_bg,
                                            (!txt.trim().is_empty()).then_some(txt.as_str()),
                                            &imgs,
                                        );
                                        let _ = tx.send(res);
                                    });
                                    let win = w.window_handle();
                                    cx.spawn(async move |cx| {
                                        loop {
                                            cx.background_executor()
                                                .timer(std::time::Duration::from_millis(80))
                                                .await;
                                            match rx.try_recv() {
                                                Ok(res) => {
                                                    let _ = win.update(cx, |_, w, cx| {
                                                        let _ = o_bg.update(cx, |v, cx| {
                                                            if v.ticket != ticket {
                                                                return;
                                                            }
                                                            match res {
                                                                Ok((_, saved)) => {
                                                                    v.error = None;
                                                                    v.receipt = Some(format!(
                                                                        "已追加原始需求（附 {} 张图片）",
                                                                        saved.len()
                                                                    ));
                                                                    v.refresh_documents(true, false, w, cx);
                                                                    if v.board.is_some() {
                                                                        v.read_work(false, w, cx);
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    v.error = Some(format!(
                                                                        "追加原始需求失败 · {e}"
                                                                    ));
                                                                }
                                                            }
                                                            cx.notify();
                                                        });
                                                    });
                                                    break;
                                                }
                                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                                    let _ = win.update(cx, |_, _, cx| {
                                                        let _ = o_bg.update(cx, |v, cx| {
                                                            if v.ticket == ticket {
                                                                v.error = Some("追加原始需求后台任务异常中断".into());
                                                                cx.notify();
                                                            }
                                                        });
                                                    });
                                                    break;
                                                }
                                                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                                            }
                                        }
                                    })
                                    .detach();
                                }),
                        ),
                )
        });
    }

    /// 打开「晋升为知识文档」弹窗，自动回填 handoff 摘要并建立 `[[需求ID]]` 双链。
    fn open_promote_knowledge_dialog(
        &self,
        vault: LocalVault,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prefill = vault
            .read_requirement_handoff(&req_id)
            .ok()
            .flatten()
            .unwrap_or_default();
        let title_in =
            cx.new(|cx| InputState::new(w, cx).placeholder("例如：CI/CD 抽屉布局与事件总线方案"));
        let slug_in =
            cx.new(|cx| InputState::new(w, cx).placeholder("可选简称（如：抽屉布局方案）"));
        let body_in = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(8)
                .default_value(prefill)
                .placeholder("填写可长期复用的结论、约束或排障方法…")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let o_save = owner.clone();
            let (ti, si, bi) = (title_in.clone(), slug_in.clone(), body_in.clone());
            let v_save = vault.clone();
            let rid = req_id.clone();
            dialog
                .title(format!("晋升为知识文档 · {req_id}"))
                .description("将在本区知识目录创建新文档并自动添加 Obsidian 反向双链。")
                .width(px(600.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(div().text_xs().child("知识标题"))
                                        .child(Input::new(&title_in).small()),
                                )
                                .child(
                                    v_flex()
                                        .w(px(180.))
                                        .gap_1()
                                        .child(div().text_xs().child("简称（可选）"))
                                        .child(Input::new(&slug_in).small()),
                                ),
                        )
                        .child(div().text_xs().child("正文内容"))
                        .child(Textarea::new(&body_in).h(px(200.))),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("promote-know-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("promote-know-save")
                                .small()
                                .primary()
                                .label("创建知识文档")
                                .on_click(move |_, w, cx| {
                                    let title = ti.read(cx).value().trim().to_owned();
                                    let slug = si.read(cx).value().trim().to_owned();
                                    let body = bi.read(cx).value().to_string();
                                    if title.is_empty() || body.trim().is_empty() {
                                        let _ = o_save.update(cx, |v, cx| {
                                            v.error = Some("请填写知识标题与正文内容".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let v_bg = v_save.clone();
                                    let rid_bg = rid.clone();
                                    let o_bg = o_save.clone();
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    std::thread::spawn(move || {
                                        let res = v_bg.promote_requirement_knowledge(
                                            &rid_bg, &title, &slug, &body,
                                        );
                                        let _ = tx.send(res);
                                    });
                                    let win = w.window_handle();
                                    cx.spawn(async move |cx| {
                                        loop {
                                            cx.background_executor()
                                                .timer(std::time::Duration::from_millis(80))
                                                .await;
                                            if let Ok(res) = rx.try_recv() {
                                                let _ = win.update(cx, |_, w, cx| {
                                                    let _ = o_bg.update(cx, |v, cx| {
                                                        match res {
                                                            Ok(path) => {
                                                                v.error = None;
                                                                v.receipt = Some(format!(
                                                                    "已晋升为知识文档：{}",
                                                                    path.file_name()
                                                                        .and_then(|s| s.to_str())
                                                                        .unwrap_or("新文档")
                                                                ));
                                                                v.refresh_documents(
                                                                    true, false, w, cx,
                                                                );
                                                            }
                                                            Err(e) => {
                                                                v.error = Some(format!(
                                                                    "晋升知识文档失败 · {e}"
                                                                ));
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                });
                                                break;
                                            }
                                        }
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
                        .max_h(px(300.))
                        .overflow_y_scroll()
                        .child(text.clone()),
                )
        });
    }

    /// 三份原文按冲突当时的事实冻结，不通过重试强行覆盖磁盘。
    pub(super) fn show_conflict(&self, window: &mut Window, cx: &mut App) {
        let Some(conflict) = self
            .desk
            .as_ref()
            .and_then(|d| d.editor.as_ref())
            .and_then(|e| e.conflict.as_ref())
        else {
            return;
        };
        Self::show_versions(conflict, window, cx);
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
                                .max_h(px(280.))
                                .overflow_y_scroll()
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
