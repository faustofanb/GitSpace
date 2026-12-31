//! Git 仓库文件树浏览、只读代码预览与选区复制交互。

use super::*;

impl WorkspacePreview {
    /// 仓库全部文件的可搜索目录列表（虚拟化渲染）。
    pub(super) fn repo_files_list(
        &self,
        p: &GitPage,
        list_focused: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut container = v_flex().flex_1().min_h_0().child(
            div().p_2().flex_shrink_0().child(
                Input::new(&p.repo_files.search)
                    .small()
                    .prefix(shell::icon("search"))
                    .cleanable(true),
            ),
        );
        if self.is_loading(Lane::GitTree) && !p.repo_files.loaded {
            return container
                .child(shell::skeleton_list(8, cx))
                .into_any_element();
        }
        if p.repo_files.filtered.is_empty() {
            return container
                .child(shell::empty(
                    "folder-tree",
                    "无匹配文件",
                    "调整搜索关键词或刷新仓库文件。",
                    cx,
                ))
                .into_any_element();
        }
        let entries = p.repo_files.entries(p.file_tree_mode, cx);
        let count = entries.len();
        container = container.child(
            uniform_list(
                "repo-all-files",
                count,
                cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                    let Some(p) = &v.git else { return vec![] };
                    range
                        .filter_map(|pos| match entries.get(pos)? {
                            FileEntry::Dir {
                                key,
                                name,
                                depth,
                                count,
                                folded,
                            } => {
                                let toggle_key = key.clone();
                                let indent = 8. + (*depth).min(16) as f32 * 14.;
                                Some(
                                    shell::row(("rdir", pos), false, false, cx)
                                        .h(px(26.))
                                        .pl(px(indent))
                                        .gap_1()
                                        .text_size(crate::themes::type_scale(cx).compact)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            shell::icon(if *folded {
                                                "chevron-right"
                                            } else {
                                                "chevron-down"
                                            })
                                            .size(px(13.)),
                                        )
                                        .child(
                                            shell::icon(if *folded {
                                                "folder"
                                            } else {
                                                "folder-open"
                                            })
                                            .size(px(14.)),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().truncate().child(name.clone()),
                                        )
                                        .child(shell::count_badge(*count, cx))
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(p) = &mut v.git {
                                                p.repo_files.toggle_dir(toggle_key.clone());
                                                cx.notify();
                                            }
                                        }))
                                        .into_any_element(),
                                )
                            }
                            FileEntry::File { index, depth } => {
                                let path = p.repo_files.filtered.get(*index)?.clone();
                                let selected = p.repo_files.selected.as_ref() == Some(&path);
                                let display = path.display().to_string();
                                let copy = display.clone();
                                let hist_path = path.clone();
                                let label = if p.file_tree_mode {
                                    path.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned()
                                } else {
                                    display.clone()
                                };
                                let indent = 8.
                                    + (*depth).min(16) as f32 * 14.
                                    + if p.file_tree_mode { 16. } else { 0. };
                                let owner = cx.weak_entity();
                                Some(
                                    shell::selectable_row_focused(
                                        ("rfile", *index),
                                        selected,
                                        list_focused,
                                        cx,
                                    )
                                    .h(px(26.))
                                    .pl(px(indent))
                                    .gap_1p5()
                                    .text_size(crate::themes::type_scale(cx).compact)
                                    .child(shell::file_type_icon(&path, false, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .when(selected, |e| e.font_weight(FontWeight::SEMIBOLD))
                                            .truncate()
                                            .child(label),
                                    )
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(display.clone()).build(w, cx)
                                    })
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        if let Some(fh) =
                                            v.git.as_ref().map(|p| p.layout.list_focus.clone())
                                        {
                                            w.focus(&fh, cx);
                                        }
                                        v.load_repo_file_preview(path.clone(), w, cx);
                                    }))
                                    .context_menu(move |menu, w, cx| {
                                        let _ = &copy;
                                        let hp = hist_path.clone();
                                        let o = owner.clone();
                                        let menu = append_open_and_locate_items(
                                            menu,
                                            &o,
                                            hp.clone(),
                                            OpenMenuOpts {
                                                is_dir: false,
                                                is_deleted: false,
                                                allow_repo_files: false,
                                            },
                                            w,
                                            cx,
                                        );
                                        let menu = menu.separator();
                                        let menu = append_copy_path_items(
                                            menu,
                                            &o,
                                            hp.clone(),
                                            false,
                                            false,
                                            None,
                                        );
                                        menu.separator()
                                            .item(
                                                PopupMenuItem::new("查看此文件历史")
                                                    .icon(shell::icon("file-clock"))
                                                    .on_click(move |_, w, cx| {
                                                        let _ = o.update(cx, |v, cx| {
                                                            v.search_file_history(&hp, w, cx);
                                                        });
                                                    }),
                                            )
                                            .scrollable(true)
                                            .max_h(px(460.))
                                    })
                                    .into_any_element(),
                                )
                            }
                        })
                        .collect()
                }),
            )
            .track_scroll(&p.repo_files.list_scroll)
            .flex_1()
            .min_h_0()
            .mx_1(),
        );
        container
            .child(
                shell::footer_bar(cx)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("共 {} 个文件", p.repo_files.filtered.len())),
                    )
                    .child(
                        shell::tool(
                            "toggle-repo-tree",
                            if p.file_tree_mode {
                                "list"
                            } else {
                                "list-tree"
                            },
                            if p.file_tree_mode {
                                "切换平铺列表"
                            } else {
                                "切换目录树"
                            },
                        )
                        .xsmall()
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.file_tree_mode = !p.file_tree_mode;
                                v.persist_ui_state(cx);
                                cx.notify();
                            }
                        })),
                    ),
            )
            .into_any_element()
    }

    /// 复制「仓库文件」预览面板中当前选中的文本（保留原始 `\t`）。
    pub(in crate::preview::git) fn copy_repo_file_selection(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        let extracted = self.git.as_ref().and_then(|p| {
            if !p.repo_files.selection.has_selection() {
                return None;
            }
            let raw_lines: Vec<String> = p
                .repo_files
                .preview
                .as_ref()
                .filter(|prev| !prev.binary)
                .and_then(|prev| prev.text.as_deref())
                .map(|t| t.lines().map(str::to_owned).collect())?;
            let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8) as usize;
            let text = p
                .repo_files
                .selection
                .selected_text(&raw_lines, tab_width)?;
            let count = p.repo_files.selection.selected_line_count(raw_lines.len());
            Some((text, count))
        });
        let Some((text, lines)) = extracted else {
            return false;
        };
        let chars = text.chars().count();
        self.copy_with_receipt(
            text,
            format!("已复制选中内容 · {lines} 行（{chars} 字符）"),
            cx,
        );
        true
    }

    /// 清空「仓库文件」预览面板中的文本选区。
    pub(in crate::preview) fn clear_repo_file_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = &mut self.git else {
            return false;
        };
        if p.repo_files.selection.clear() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 结束「仓库文件」预览面板的左键拖选。
    fn end_repo_file_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && p.repo_files.selection.end_drag()
        {
            cx.notify();
        }
    }

    /// 仓库文件只读代码预览面板（带等宽行号、语法高亮、选择复制、全部复制、二进制检测与截断提示）。
    pub(super) fn repo_file_panel(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        self.with_file_annotations(p, self.repo_file_content(p, cx), cx)
    }

    /// 在当前预览版本上定位选段，不复用之前打开的差异行号。
    fn annotate_repo_selection(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Files {
            return;
        }
        let files = &p.repo_files;
        let Some(path) = &files.selected else { return };
        let Some((start, _)) = files.selection.normalized() else {
            return;
        };
        let Some(snippet) = files.selection.selected_text(
            &files.preview_lines,
            self.app_prefs.git.default_tab_width.clamp(2, 8) as usize,
        ) else {
            return;
        };
        let key = format!(
            "file:{}",
            files.loaded_oid.as_ref().map_or("working", Oid::as_str)
        );
        self.open_line_annotation_dialog(
            path.display().to_string(),
            key,
            false,
            start.line_idx + 1,
            snippet,
            None,
            w,
            cx,
        );
    }

    /// 仓库浏览区保留现有只读文本、语法高亮和快捷键。
    fn repo_file_content(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let panel = pane(cx)
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_repo_file_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_repo_file_drag(cx)),
            );
        let Some(path) = &p.repo_files.selected else {
            return panel
                .child(shell::toolbar(cx).child(shell::title("文件预览")))
                .child(shell::empty(
                    "file-text",
                    "选择文件",
                    "从中间文件树点击任意文件进行只读预览。",
                    cx,
                ));
        };
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let full = path.display().to_string();
        let hist_path = path.clone();
        let ed_rel_path = path.clone();
        let reveal_rel_path = path.clone();
        let has_copy_all = p
            .repo_files
            .preview
            .as_ref()
            .is_some_and(|prev| !prev.binary && prev.text.is_some());
        let copy_all_name = file_name.clone();
        let rf_has_sel = p.repo_files.selection.has_selection();
        let rf_sel_lines = p
            .repo_files
            .preview
            .as_ref()
            .and_then(|prev| prev.text.as_deref())
            .map_or(0, |t| {
                p.repo_files
                    .selection
                    .selected_line_count(t.lines().count())
            });
        let header = shell::toolbar(cx)
            .px_2()
            .gap_1()
            .child(
                shell::icon(shell::file_icon(path))
                    .size(px(15.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(shell::text("rf-title", file_name))
            .when_some(p.repo_files.preview.as_ref(), |bar, prev| {
                bar.child(shell::badge(
                    if prev.bytes >= 1024 {
                        format!("{:.1} KB", prev.bytes as f64 / 1024.0)
                    } else {
                        format!("{} B", prev.bytes)
                    },
                    shell::Tone::Neutral,
                    cx,
                ))
            })
            .when(rf_has_sel, |bar| {
                bar.child(
                    Button::new("rf-copy-sel")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("copy").size(px(13.)))
                        .label(if rf_sel_lines > 1 {
                            format!("复制选中 ({rf_sel_lines} 行)")
                        } else {
                            "复制选中".to_owned()
                        })
                        .tooltip("复制当前选中内容   ⌘C")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.copy_repo_file_selection(cx);
                        })),
                )
            })
            .when(has_copy_all, |bar| {
                bar.child(
                    Button::new("rf-copy-all")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("clipboard-copy").size(px(13.)))
                        .label("全部复制")
                        .tooltip("复制当前文件全部预览文本")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let Some(text) = v
                                .git
                                .as_ref()
                                .and_then(|p| p.repo_files.preview.as_ref())
                                .filter(|prev| !prev.binary)
                                .and_then(|prev| prev.text.clone())
                            else {
                                return;
                            };
                            let lines = text.lines().count();
                            let chars = text.chars().count();
                            v.copy_with_receipt(
                                text,
                                format!(
                                    "已复制全部内容 · {copy_all_name}（{lines} 行，{chars} 字符）"
                                ),
                                cx,
                            );
                        })),
                )
            })
            .when(
                crate::preview::image_support::is_svg_path(path)
                    && p.repo_files.preview_image.is_some()
                    && p.repo_files
                        .preview
                        .as_ref()
                        .is_some_and(|prev| !prev.binary),
                |bar| {
                    let showing_src = p.repo_files.preview_svg_source;
                    bar.child(
                        Button::new("rf-svg-toggle")
                            .xsmall()
                            .outline()
                            .label(if showing_src {
                                "图片预览"
                            } else {
                                "SVG 源码"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.repo_files.preview_svg_source =
                                        !p.repo_files.preview_svg_source;
                                    cx.notify();
                                }
                            })),
                    )
                },
            )
            .child(
                Button::new("rf-open-editor")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("code").size(px(13.)))
                    .tooltip("用默认编辑器打开")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let (Some((_, repo_rel, _)), Some(abs)) = (
                            v.git_checkout_open_context(),
                            v.resolve_checkout_path(&ed_rel_path),
                        ) {
                            v.open_file_in_external(abs, &repo_rel, None, false, cx);
                        }
                    })),
            )
            .child(
                Button::new("rf-reveal")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("folder-open").size(px(13.)))
                    .tooltip("在访达中显示")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(abs) = v.resolve_checkout_path(&reveal_rel_path) {
                            v.reveal_path_in_finder(abs, cx);
                        }
                    })),
            )
            .child(
                Button::new("rf-blame")
                    .xsmall()
                    .when(p.repo_files.annotate, Button::primary)
                    .when(!p.repo_files.annotate, Button::ghost)
                    .icon(shell::icon("user-round-search").size(px(13.)))
                    .label("Blame")
                    .tooltip("显示或隐藏逐行提交信息（Blame），悬停看详情、点击跳提交")
                    .disabled(self.git_busy())
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.toggle_repo_file_origins(w, cx);
                    })),
            )
            .child(
                Button::new("rf-history")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("file-clock").size(px(13.)))
                    .label("文件历史")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.search_file_history(&hist_path, w, cx);
                    })),
            )
            .child(
                Button::new("rf-copy")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy").size(px(13.)))
                    .tooltip("复制相对路径")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.copy_with_receipt(full.clone(), format!("已复制相对路径 · {full}"), cx);
                    })),
            )
            .child(
                shell::tool(
                    "rf-dock",
                    if p.layout.bottom {
                        "panel-right"
                    } else {
                        "panel-bottom"
                    },
                    if p.layout.bottom {
                        "停靠右侧"
                    } else {
                        "停靠下方"
                    },
                )
                .xsmall()
                .on_click(cx.listener(|v, _, _, cx| v.toggle_detail_bottom(cx))),
            );
        if self.is_loading(Lane::GitFile) && p.repo_files.preview.is_none() {
            return panel.child(header).child(shell::skeleton_list(10, cx));
        }
        let Some(preview) = &p.repo_files.preview else {
            return panel.child(header).child(shell::empty(
                "file-text",
                "等待读取",
                "文件尚未加载。",
                cx,
            ));
        };
        let is_svg_file = crate::preview::image_support::is_svg_path(path);
        if let Some(img_path) = p.repo_files.preview_image.clone()
            && (preview.binary || (is_svg_file && !p.repo_files.preview_svg_source))
        {
            let ext_label = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("IMAGE")
                .to_ascii_uppercase();
            let size_label = crate::preview::image_support::format_image_bytes(preview.bytes);
            let t = cx.theme();
            return panel.child(header).child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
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
                                img(img_path)
                                    .max_w_full()
                                    .max_h_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .child(format!("{ext_label} · {size_label} · 只读图片预览")),
                    ),
            );
        }
        if preview.binary {
            return panel.child(header).child(shell::empty(
                "file-code",
                "二进制文件",
                "当前文件包含二进制内容，不支持文本预览。",
                cx,
            ));
        }
        let raw_lines = p.repo_files.preview_lines.clone();
        let line_count = raw_lines.len();
        let lang = syntax::Lang::from_path(path);
        let syntax_on = self.ui_state.git_syntax_highlight;
        let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8) as usize;
        let cached_tokens = if syntax_on && lang != syntax::Lang::Plain {
            p.repo_files
                .preview_syntax
                .as_ref()
                .filter(|(l, tw, _)| *l == lang && usize::from(*tw) == tab_width)
                .map(|(_, _, toks)| toks.clone())
        } else {
            None
        };
        let code_size = cx.theme().mono_font_size;
        let code_px = f32::from(code_size).clamp(10.0, 20.0);
        let row_h = px((code_px * 1.65).round().max(18.0));
        let mut out = panel.child(header);
        if preview.truncated {
            out = out.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(cx.theme().warning.opacity(0.1))
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child("文件较大，仅展示前 512 KB 内容。"),
            );
        }
        let annotate = p.repo_files.annotate;
        let origins: Arc<Vec<LineOrigin>> = if annotate {
            Arc::clone(&p.repo_files.origins)
        } else {
            Arc::new(Vec::new())
        };
        let owner_rf = cx.weak_entity();
        let raw_for_list = raw_lines.clone();
        out.child(
            uniform_list(
                "repo-file-lines",
                line_count,
                cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                    let Some(p) = &v.git else { return vec![] };
                    let syn_pal = crate::themes::syntax_palette_for(cx);
                    let theme = cx.theme();
                    let sel = &p.repo_files.selection;
                    let raw_for_list_outer = raw_for_list.clone();
                    let tokens_outer = cached_tokens.clone();
                    range
                        .filter_map(|i| {
                            let raw = raw_for_list_outer.get(i)?;
                            let disp = super::super::diff_selection::expand_tabs(raw, tab_width);
                            let (sel_range, empty_sel_bg) = sel.selection_range_for_line(i, &disp);
                            let sel_mark = sel_range.map(|r| (r, theme.selection));
                            let syntax_hl = match &tokens_outer {
                                Some(all) => all
                                    .get(i)
                                    .map(|toks| {
                                        syntax::slice_tokens_with_palette(
                                            toks,
                                            0..disp.len(),
                                            syn_pal,
                                        )
                                    })
                                    .unwrap_or_default(),
                                None if syntax_on && lang != syntax::Lang::Plain => {
                                    syntax::highlight_line_with_palette(lang, &disp, syn_pal)
                                }
                                None => vec![],
                            };
                            let merged = syntax::merge_highlights(syntax_hl, &[], sel_mark);
                            let styled = StyledText::new(disp.clone()).with_highlights(merged);
                            let layout_down = styled.layout().clone();
                            let layout_move = styled.layout().clone();
                            let disp_len = disp.len();
                            let disp_down = disp.clone();
                            let disp_move = disp;
                            let o_ln_down = owner_rf.clone();
                            let o_ln_move = owner_rf.clone();
                            let o_code_down = owner_rf.clone();
                            let o_code_move = owner_rf.clone();
                            let o_ctx = owner_rf.clone();
                            let has_sel_row = sel.has_selection();
                            let raw_line_copy = raw.clone();
                            let raw_all_ln = raw_for_list_outer.clone();
                            let raw_all_code = raw_for_list_outer.clone();
                            let raw_all_ctx = raw_for_list_outer.clone();
                            let blame_cell = annotate.then(|| {
                                let origin = origins.get(i);
                                let prev_oid = i
                                    .checked_sub(1)
                                    .and_then(|k| origins.get(k))
                                    .map(|o| &o.oid);
                                let same_run = origin.is_some_and(|cur| prev_oid == Some(&cur.oid));
                                diff::blame_gutter_cell(
                                    "rf-origin",
                                    i,
                                    origin,
                                    same_run,
                                    true,
                                    i > 0,
                                    &owner_rf,
                                    cx,
                                )
                            });
                            Some(
                                h_flex()
                                    .id(("rf-row", i))
                                    .h(row_h)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(code_size)
                                    .line_height(row_h)
                                    .child(
                                        h_flex()
                                            .id(("rf-ln", i))
                                            .w(px(48.))
                                            .h_full()
                                            .pr_2()
                                            .justify_end()
                                            .items_center()
                                            .flex_shrink_0()
                                            .cursor_pointer()
                                            .text_color(theme.muted_foreground)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, w, cx| {
                                                    cx.stop_propagation();
                                                    let _ = o_ln_down.update(cx, |v, cx| {
                                                        if let Some(p) = &mut v.git {
                                                            w.focus(&p.layout.detail_focus, cx);
                                                            let rs = &mut p.repo_files.selection;
                                                            rs.selected_line = Some(i);
                                                            let s_pt = DiffPoint {
                                                                line_idx: i,
                                                                byte_offset: 0,
                                                            };
                                                            let e_pt = DiffPoint {
                                                                line_idx: i,
                                                                byte_offset: disp_len,
                                                            };
                                                            let anchor = if ev.modifiers.shift
                                                                && let Some((a, _)) = rs.selection
                                                            {
                                                                DiffPoint {
                                                                    line_idx: a.line_idx,
                                                                    byte_offset: 0,
                                                                }
                                                            } else {
                                                                s_pt
                                                            };
                                                            let focus = if anchor.line_idx <= i {
                                                                e_pt
                                                            } else {
                                                                s_pt
                                                            };
                                                            rs.selection = Some((anchor, focus));
                                                            rs.dragging = true;
                                                            rs.line_drag = true;
                                                            cx.notify();
                                                        }
                                                    });
                                                },
                                            )
                                            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                                                let dragging = o_ln_move.upgrade().is_some_and(|v| {
                                                    v.read(cx)
                                                        .git
                                                        .as_ref()
                                                        .is_some_and(|p| p.repo_files.selection.dragging)
                                                });
                                                if !dragging {
                                                    return;
                                                }
                                                if ev.pressed_button != Some(MouseButton::Left) {
                                                    let _ = o_ln_move.update(cx, |v, cx| {
                                                        v.end_repo_file_drag(cx)
                                                    });
                                                    return;
                                                }
                                                let _ = o_ln_move.update(cx, |v, cx| {
                                                    if let Some(p) = &mut v.git {
                                                        let rs = &mut p.repo_files.selection;
                                                        if let Some((a, f)) = &mut rs.selection {
                                                            let target = if i >= a.line_idx {
                                                                (
                                                                    0,
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: disp_len,
                                                                    },
                                                                )
                                                            } else {
                                                                let al = raw_all_ln
                                                                    .get(a.line_idx)
                                                                    .map_or(0, |s| {
                                                                        super::super::diff_selection::expand_tabs(
                                                                            s, tab_width,
                                                                        )
                                                                        .len()
                                                                    });
                                                                (
                                                                    al,
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: 0,
                                                                    },
                                                                )
                                                            };
                                                            if a.byte_offset != target.0
                                                                || *f != target.1
                                                            {
                                                                a.byte_offset = target.0;
                                                                *f = target.1;
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                });
                                            })
                                            .child((i + 1).to_string()),
                                    )
                                    .when_some(blame_cell, |row, cell| row.child(cell))
                                    .child(
                                        h_flex()
                                            .id(("rf-code", i))
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .pl_2p5()
                                            .items_center()
                                            .cursor_text()
                                            .when(empty_sel_bg, |e| {
                                                e.bg(theme.selection.opacity(0.65))
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, w, cx| {
                                                    cx.stop_propagation();
                                                    let rel = if disp_len == 0 {
                                                        0
                                                    } else {
                                                        let ix = match layout_down
                                                            .index_for_position(ev.position)
                                                        {
                                                            Ok(k) | Err(k) => k,
                                                        };
                                                        clamp_char_boundary(&disp_down, ix)
                                                    };
                                                    let pt = DiffPoint {
                                                        line_idx: i,
                                                        byte_offset: rel,
                                                    };
                                                    let _ = o_code_down.update(cx, |v, cx| {
                                                        if let Some(p) = &mut v.git {
                                                            w.focus(&p.layout.detail_focus, cx);
                                                            let rs = &mut p.repo_files.selection;
                                                            rs.selected_line = Some(i);
                                                            if ev.click_count >= 3 {
                                                                rs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: 0,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: disp_len,
                                                                    },
                                                                ));
                                                                rs.dragging = false;
                                                                rs.line_drag = false;
                                                            } else if ev.click_count == 2 {
                                                                let wr =
                                                                    word_range_at(&disp_down, rel);
                                                                rs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.start,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.end,
                                                                    },
                                                                ));
                                                                rs.dragging = false;
                                                                rs.line_drag = false;
                                                            } else if ev.modifiers.shift {
                                                                let anchor = rs
                                                                    .selection
                                                                    .map(|(a, _)| a)
                                                                    .unwrap_or(pt);
                                                                rs.selection = Some((anchor, pt));
                                                                rs.dragging = true;
                                                                rs.line_drag = false;
                                                            } else {
                                                                rs.selection = Some((pt, pt));
                                                                rs.dragging = true;
                                                                rs.line_drag = false;
                                                            }
                                                            cx.notify();
                                                        }
                                                    });
                                                },
                                            )
                                            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                                                let state = o_code_move.upgrade().and_then(|v| {
                                                    let p = v.read(cx).git.as_ref()?;
                                                    let rs = &p.repo_files.selection;
                                                    if !rs.dragging {
                                                        return None;
                                                    }
                                                    Some((rs.line_drag, rs.selection?.0.line_idx))
                                                });
                                                let Some((line_drag, anchor_line)) = state else {
                                                    return;
                                                };
                                                if ev.pressed_button != Some(MouseButton::Left) {
                                                    let _ = o_code_move.update(cx, |v, cx| {
                                                        v.end_repo_file_drag(cx)
                                                    });
                                                    return;
                                                }
                                                let rel = if line_drag {
                                                    if i >= anchor_line { disp_len } else { 0 }
                                                } else if disp_len == 0 {
                                                    0
                                                } else {
                                                    let ix = match layout_move
                                                        .index_for_position(ev.position)
                                                    {
                                                        Ok(k) | Err(k) => k,
                                                    };
                                                    clamp_char_boundary(&disp_move, ix)
                                                };
                                                let pt = DiffPoint {
                                                    line_idx: i,
                                                    byte_offset: rel,
                                                };
                                                let _ = o_code_move.update(cx, |v, cx| {
                                                    if let Some(p) = &mut v.git {
                                                        let rs = &mut p.repo_files.selection;
                                                        if let Some((a, f)) = &mut rs.selection {
                                                            if line_drag {
                                                                let new_ao = if i >= a.line_idx {
                                                                    0
                                                                } else {
                                                                    raw_all_code
                                                                        .get(a.line_idx)
                                                                        .map_or(0, |s| {
                                                                            super::super::diff_selection::expand_tabs(
                                                                                s, tab_width,
                                                                            )
                                                                            .len()
                                                                        })
                                                                };
                                                                if a.byte_offset != new_ao
                                                                    || *f != pt
                                                                {
                                                                    a.byte_offset = new_ao;
                                                                    *f = pt;
                                                                    cx.notify();
                                                                }
                                                            } else if *f != pt {
                                                                *f = pt;
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                });
                                            })
                                            .child(div().whitespace_nowrap().child(styled)),
                                    )
                                    .context_menu(move |mut menu, _, _| {
                                        let o_sel = o_ctx.clone();
                                        let o_line = o_ctx.clone();
                                        let o_all = o_ctx.clone();
                                        let o_sa = o_ctx.clone();
                                        let lc = raw_line_copy.clone();
                                        let all_ref = raw_all_ctx.clone();
                                        let all_ref2 = raw_all_ctx.clone();
                                        if has_sel_row {
                                            let o_note = o_ctx.clone();
                                            menu = menu
                                                .item(PopupMenuItem::new("批注选中代码…")
                                                    .icon(shell::menu_icon("file-pen-line"))
                                                    .on_click(move |_,w,cx|{
                                                        let _=o_note.update(cx,|v,cx| v.annotate_repo_selection(w,cx));
                                                    }))
                                                .item(
                                                    PopupMenuItem::new("复制选中内容   ⌘C")
                                                        .icon(shell::icon("copy"))
                                                        .on_click(move |_, _, cx| {
                                                            let _ = o_sel.update(cx, |v, cx| {
                                                                v.copy_repo_file_selection(cx);
                                                            });
                                                        }),
                                                )
                                                .separator();
                                        }
                                        menu.item(
                                            PopupMenuItem::new("复制当前行")
                                                .icon(shell::icon("copy"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o_line.update(cx, |v, cx| {
                                                        v.copy_with_receipt(
                                                            lc.clone(),
                                                            format!("已复制当前行 (L{})", i + 1),
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("全部复制")
                                                .icon(shell::icon("clipboard-copy"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o_all.update(cx, |v, cx| {
                                                        let text = all_ref.join("\n");
                                                        let chars = text.chars().count();
                                                        v.copy_with_receipt(
                                                            text,
                                                            format!(
                                                                "已复制全部内容（{} 行，{chars} 字符）",
                                                                all_ref.len()
                                                            ),
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("全选   ⌘A")
                                                .icon(shell::icon("check"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o_sa.update(cx, |v, cx| {
                                                        if let Some(p) = &mut v.git
                                                            && p.repo_files
                                                                .selection
                                                                .select_all(&all_ref2, tab_width)
                                                        {
                                                            cx.notify();
                                                        }
                                                    });
                                                }),
                                        )
                                    }),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&p.repo_files.preview_scroll)
            .flex_1()
            .min_h_0(),
        )
    }
}
