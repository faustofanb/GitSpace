//! 差异视图渲染、行号批注侧栏与交互回调。

use super::*;

impl WorkspacePreview {
    /// 由用户显式请求一次行来源（支持已提交、工作区、冲突与暂存区；仅缓存已提交版本）。
    pub(in crate::preview) fn toggle_origins(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        if p.checkpoints.active_diff.is_some() {
            return;
        }
        let Some(file) = p.detail.row.and_then(|i| p.detail.files.get(i)).cloned() else {
            return;
        };
        if file.side == Side::New || file.code == 'D' {
            return;
        }
        let patch = &mut p.detail.patch;
        if !patch.origins.is_empty() {
            patch.annotate = !patch.annotate;
            cx.notify();
            return;
        }
        let checkout = p.query.checkout.clone();
        let side_oid = match &file.side {
            Side::Commit { oid, .. } => Some(oid.clone()),
            _ => None,
        };
        if let Some(oid) = &side_oid
            && let Some(cached) = self.git_cache.get_origins(&checkout, oid, &file.path)
        {
            patch.show_origins((*cached).clone());
            cx.notify();
            return;
        }
        let count = patch
            .diff
            .as_ref()
            .and_then(|d| d.0.iter().rev().find_map(|l| l.new))
            .unwrap_or(0);
        let h = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "blame:{}:{}:{:?}",
            checkout.git_dir.display(),
            file.path.display(),
            side_oid
        ));
        self.run_read(
            Lane::GitBlame,
            "读取逐行提交信息 (Blame)",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let items =
                    LocalWorkspace::with_cancel(db, catalog, cancel).line_origins(&h, &file)?;
                if count > 0 && items.is_empty() {
                    return Err(io::Error::other("未获取到该文件的逐行来源信息"));
                }
                Ok(Response::Origins {
                    checkout,
                    file,
                    oid: side_oid,
                    origins: Arc::new(items),
                }
                .outcome())
            },
        );
    }

    /// 结束当前差异文本拖选。
    pub(in crate::preview) fn end_diff_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && (p.detail.patch.dragging
                || p.detail.patch.line_drag
                || p.detail.patch.fallback_sel.end_drag())
        {
            p.detail.patch.dragging = false;
            p.detail.patch.line_drag = false;
            cx.notify();
        }
    }

    /// 惰性复制指定变更块内容（含 `+/-` 前缀），避免渲染热路径预拷贝。
    pub(in crate::preview) fn copy_diff_hunk(&mut self, hunk_id: usize, cx: &mut Context<Self>) {
        let extracted = self
            .git
            .as_ref()
            .and_then(|p| p.detail.patch.hunk_text(hunk_id, true));
        let Some(text) = extracted else {
            return;
        };
        let lines = text.lines().count();
        self.copy_with_receipt(text, format!("已复制当前变更块 · {lines} 行"), cx);
    }

    /// 惰性复制完整统一差异文本（含 `+/-` 前缀），避免渲染热路径预拷贝。
    pub(in crate::preview) fn copy_diff_unified_all(&mut self, cx: &mut Context<Self>) {
        let extracted = self
            .git
            .as_ref()
            .and_then(|p| p.detail.patch.full_diff_text());
        let Some(text) = extracted else {
            return;
        };
        let lines = text.lines().count();
        self.copy_with_receipt(text, format!("已复制全部差异 · {lines} 行"), cx);
    }

    /// 清空差异文本选区（供 `Esc` 调用），返回此前是否存在非空选区。
    pub(in crate::preview) fn clear_diff_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = &mut self.git else {
            return false;
        };
        if p.detail.patch.clear_selection() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 复制差异视图中当前选中的文本（或指定模式携带 `+/-` 前缀）。
    pub(in crate::preview) fn copy_diff_selection(
        &mut self,
        with_signs: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let extracted = self.git.as_ref().and_then(|p| {
            let patch = &p.detail.patch;
            if patch.has_selection() {
                let text = patch.selected_text(with_signs)?;
                let lines = patch.selected_line_count();
                Some((text, lines))
            } else if patch.diff.is_none() && patch.fallback_sel.has_selection() {
                let raw = patch.fallback_raw_lines_cached();
                let text = patch
                    .fallback_sel
                    .selected_text(&raw, patch.tab_width.max(1) as usize)?;
                let lines = patch.fallback_sel.selected_line_count(raw.len());
                Some((text, lines))
            } else {
                None
            }
        });
        let Some((text, lines)) = extracted else {
            return false;
        };
        let chars = text.chars().count();
        let label = if with_signs {
            format!("已复制选中差异 · {lines} 行（{chars} 字符）")
        } else {
            format!("已复制选中内容 · {lines} 行（{chars} 字符）")
        };
        self.copy_with_receipt(text, label, cx);
        true
    }

    /// 全部复制当前差异文件代码（优先新版本全文，全删文件回退旧版本全文，无 diff 时回退 raw/note）。
    pub(in crate::preview) fn copy_diff_all(&mut self, cx: &mut Context<Self>) {
        let extracted = self
            .git
            .as_ref()
            .and_then(|p| p.detail.patch.full_copy_text());
        let Some((text, kind_label)) = extracted else {
            self.error = Some("当前差异暂无可复制的文本内容".into());
            cx.notify();
            return;
        };
        let lines = text.lines().count();
        let chars = text.chars().count();
        self.copy_with_receipt(
            text,
            format!("已复制{kind_label} · {lines} 行（{chars} 字符）"),
            cx,
        );
    }

    /// 键盘和工具栏共用同一组可见变更块，循环跳转。
    pub(in crate::preview) fn jump_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let patch = &mut p.detail.patch;
        let count = patch.hunks.len();
        if count == 0 {
            return;
        }
        patch.cursor = (patch.cursor + if forward { 1 } else { count - 1 }) % count;
        p.patch_scroll
            .scroll_to_item_strict(patch.hunks[patch.cursor].1, ScrollStrategy::Center);
        cx.notify();
    }

    /// 顶栏切换单栏、双栏、折叠和换行。文件夹层级仅作提示，保留文件名可见。
    pub(in crate::preview) fn diff_panel(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut panel = self.diff_content(p, cx);
        if p.detail.patch.diff.is_none() || p.detail.row.is_none() {
            panel = self.with_file_annotations(p, panel, cx);
        }
        let Some((row, change)) = p
            .detail
            .row
            .and_then(|i| p.detail.files.get(i).map(|c| (i, c)))
        else {
            return panel;
        };
        if p.mode != GitMode::Changes
            || !matches!(change.side, Side::Working | Side::New | Side::Index)
        {
            return panel;
        }
        let expected = change.clone();
        let checkout = p.query.checkout.clone();
        let staged = change.side == Side::Index;
        // 固定在滚动区下方，不挡住最后一行。点击时核验原检出、行和对比侧。
        panel.child(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .flex_shrink_0()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().sidebar)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(change.path.display().to_string()),
                )
                .child(
                    Button::new("diff-stage-file")
                        .small()
                        .primary()
                        .disabled(self.git_busy())
                        .icon(shell::icon(if staged { "minus" } else { "plus" }))
                        .label(if staged {
                            "取消暂存此文件"
                        } else {
                            "暂存此文件"
                        })
                        .tooltip("作用于当前整个文件，包含未选中的变更块")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if v.git.as_ref().is_some_and(|p| {
                                p.query.checkout == checkout
                                    && p.detail.row == Some(row)
                                    && p.detail.files.get(row) == Some(&expected)
                            }) {
                                v.stage_file_row(row, w, cx);
                            }
                        })),
                ),
        )
    }

    /// 差异正文与导航区。暂存动作由外层按当前检出统一装配。
    pub(in crate::preview) fn diff_content(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut panel = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_diff_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_diff_drag(cx)),
            );
        let Some(file) = p.detail.row.and_then(|i| p.detail.files.get(i)) else {
            return panel.child(shell::empty(
                "file-diff",
                "没有文件差异",
                "选择提交或有变化的文件后查看。",
                cx,
            ));
        };
        let patch = &p.detail.patch;
        let split = patch.layout.is_some_and(|s| s.0);
        let file_name = file
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let full_path = change_text(file);
        let path = file.path.display().to_string();
        let ed_rel_path = file.path.clone();
        let reveal_rel_path = file.path.clone();
        let is_deleted = file.code == 'D';
        let count = patch.hunks.len();
        let has_images = patch.image_before.is_some() || patch.image_after.is_some();
        let is_svg_img = has_images && crate::preview::image_support::is_svg_path(&file.path);
        let show_image_diff =
            has_images && (patch.diff.is_none() || (is_svg_img && !patch.show_svg_diff));
        let loading_diff = self.is_loading(Lane::GitDiff);
        let loading_blame = self.is_loading(Lane::GitBlame);
        let bar = shell::toolbar(cx)
            .gap_1()
            .px_2()
            .flex_shrink_0()
            .child(shell::file_type_icon(&file.path, is_deleted, cx))
            .when(loading_diff || loading_blame, |bar| {
                bar.child(Spinner::new().xsmall())
            })
            .child(
                div()
                    .id("patch-path")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(file_name)
                    .tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(full_path.clone()).build(w, cx)
                    }),
            )
            .child(
                Button::new("copy-file")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy"))
                    .tooltip("复制相对路径")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.copy_with_receipt(path.clone(), format!("已复制相对路径 · {path}"), cx);
                    })),
            )
            .when(!is_deleted, |bar| {
                bar.child(
                    Button::new("diff-open-editor")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("code"))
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
            })
            .child(
                Button::new("diff-reveal")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("folder-open"))
                    .tooltip(if is_deleted {
                        "在访达中显示所在目录"
                    } else {
                        "在访达中显示"
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(abs) = v.resolve_checkout_path(&reveal_rel_path) {
                            v.reveal_path_in_finder(abs, cx);
                        }
                    })),
            )
            .when(is_svg_img && patch.diff.is_some(), |bar| {
                let show_src = patch.show_svg_diff;
                bar.child(
                    Button::new("diff-svg-toggle")
                        .xsmall()
                        .outline()
                        .label(if show_src {
                            "图片预览"
                        } else {
                            "源码差异"
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.detail.patch.show_svg_diff = !p.detail.patch.show_svg_diff;
                                cx.notify();
                            }
                        })),
                )
            })
            .when(
                !show_image_diff && patch.diff.is_none() && patch.has_full_copy_text(),
                |bar| {
                    bar.child(
                        Button::new("diff-fallback-copy-all")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("clipboard-copy"))
                            .label("全部复制")
                            .tooltip("复制当前全部文本内容")
                            .on_click(cx.listener(|v, _, _, cx| v.copy_diff_all(cx))),
                    )
                },
            )
            .when(!show_image_diff && patch.diff.is_some(), |bar| {
                bar.child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(cx.theme().success.opacity(0.12))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(cx.theme().success)
                        .child(format!("+{}", patch.added)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(cx.theme().danger.opacity(0.12))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(cx.theme().danger)
                        .child(format!("−{}", patch.removed)),
                )
                .child(
                    Button::new("prev-hunk")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-up"))
                        .tooltip("上一变更块   [")
                        .on_click(cx.listener(|v, _, _, cx| v.jump_change(false, cx))),
                )
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}/{}", patch.cursor + 1, count)),
                )
                .child(
                    Button::new("next-hunk")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-down"))
                        .tooltip("下一变更块   ]")
                        .on_click(cx.listener(|v, _, _, cx| v.jump_change(true, cx))),
                )
            })
            .child(
                shell::tool(
                    "focus-diff",
                    if p.layout.focus_diff {
                        "minimize"
                    } else {
                        "maximize"
                    },
                    "放大差异或还原布局",
                )
                .xsmall()
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(p) = &mut v.git {
                        p.layout.focus_diff = !p.layout.focus_diff;
                        cx.notify();
                    }
                })),
            );
        panel = panel.child(bar);
        if file.side == Side::Conflict
            && let Some(row) = p.detail.row
        {
            let owner = cx.weak_entity();
            let ticket = self.ticket;
            let current = patch.conflict;
            panel = panel.child(
                h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .child(
                        shell::icon("circle-alert")
                            .size(px(14.))
                            .text_color(cx.theme().danger),
                    )
                    .child(
                        Button::new("conflict-versions")
                            .xsmall()
                            .outline()
                            .disabled(self.git_busy())
                            .label(current.label())
                            .child(shell::icon("chevron-down"))
                            .dropdown_menu(move |mut menu, _, _| {
                                use ConflictView::*;
                                for pair in [OursTheirs, BaseOurs, BaseTheirs, OursWorking] {
                                    let view = owner.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(pair.label())
                                            .checked(current == pair)
                                            .on_click(move |_, w, cx| {
                                                let _ = view.update(cx, |v, cx| {
                                                    if v.ticket == ticket {
                                                        v.load_patch(row, pair, w, cx)
                                                    }
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("未合并 · 只读"),
                    ),
            );
        }
        if show_image_diff {
            let t = cx.theme();
            let render_card = |label: &'static str, tone: shell::Tone, path: PathBuf| {
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.16))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(shell::badge(label, tone, cx)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .p_2()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.border.opacity(0.65))
                            .bg(t.background)
                            .overflow_hidden()
                            .child(
                                img(path)
                                    .max_w_full()
                                    .max_h_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
            };
            let content = match (patch.image_before.clone(), patch.image_after.clone()) {
                (Some(before), Some(after)) => h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap_3()
                    .p_4()
                    .overflow_hidden()
                    .child(render_card("变更前", shell::Tone::Danger, before))
                    .child(render_card("变更后", shell::Tone::Success, after))
                    .into_any_element(),
                (None, Some(after)) => h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_4()
                    .overflow_hidden()
                    .child(render_card("新增图片", shell::Tone::Success, after))
                    .into_any_element(),
                (Some(before), None) => h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_4()
                    .overflow_hidden()
                    .child(render_card("已删除图片", shell::Tone::Danger, before))
                    .into_any_element(),
                (None, None) => div().into_any_element(),
            };
            return panel.child(content);
        }
        if patch.diff.is_none() {
            let fb_lines = patch.fallback_raw_lines_cached();
            let fb_count = fb_lines.len();
            let code_size = cx.theme().mono_font_size;
            let code_px = f32::from(code_size).clamp(10.0, 20.0);
            let row_h = px((code_px * 1.65).round().max(18.0));
            let owner_fb = cx.weak_entity();
            return panel
                .when(patch.fallback_sel.has_selection(), |pl| {
                    let cnt = patch.fallback_sel.selected_line_count(fb_count);
                    pl.child(
                        h_flex()
                            .h(px(28.))
                            .px_2()
                            .gap_1()
                            .bg(cx.theme().muted.opacity(0.6))
                            .child(
                                Button::new("fb-copy-sel")
                                    .xsmall()
                                    .primary()
                                    .icon(shell::icon("copy").size(px(12.)))
                                    .label(if cnt > 1 {
                                        format!("复制选中 ({cnt} 行)")
                                    } else {
                                        "复制选中".to_owned()
                                    })
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.copy_diff_selection(false, cx);
                                    })),
                            ),
                    )
                })
                .child(
                    uniform_list(
                        "diff-fallback",
                        fb_count,
                        cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                            let Some(p) = &v.git else { return vec![] };
                            let sel = &p.detail.patch.fallback_sel;
                            let theme = cx.theme();
                            range
                                .filter_map(|i| {
                                    let raw = fb_lines.get(i)?;
                                    let disp = expand_tabs(
                                        raw,
                                        v.app_prefs.git.default_tab_width.clamp(2, 8) as usize,
                                    );
                                    let (hl_range, empty_bg) =
                                        sel.selection_range_for_line(i, &disp);
                                    let hl = hl_range
                                        .map(|r| {
                                            vec![(
                                                r,
                                                HighlightStyle {
                                                    background_color: Some(theme.selection),
                                                    ..Default::default()
                                                },
                                            )]
                                        })
                                        .unwrap_or_default();
                                    let styled = StyledText::new(disp.clone()).with_highlights(hl);
                                    let layout_down = styled.layout().clone();
                                    let layout_move = styled.layout().clone();
                                    let disp_len = disp.len();
                                    let disp_owned = disp.clone();
                                    let fb_add = disp.starts_with('+') && !disp.starts_with("+++");
                                    let fb_del = disp.starts_with('-') && !disp.starts_with("---");
                                    let fb_hdr = disp.starts_with("@@");
                                    let fb_fg = if fb_add {
                                        Some(theme.success)
                                    } else if fb_del {
                                        Some(theme.danger)
                                    } else if fb_hdr {
                                        Some(theme.muted_foreground)
                                    } else {
                                        None
                                    };
                                    let fb_bg = if empty_bg {
                                        Some(theme.selection.opacity(0.65))
                                    } else if fb_add {
                                        Some(theme.success.opacity(if theme.is_dark() {
                                            0.12
                                        } else {
                                            0.09
                                        }))
                                    } else if fb_del {
                                        Some(theme.danger.opacity(if theme.is_dark() {
                                            0.12
                                        } else {
                                            0.09
                                        }))
                                    } else if fb_hdr {
                                        Some(theme.muted.opacity(0.55))
                                    } else {
                                        None
                                    };
                                    let o_d = owner_fb.clone();
                                    let o_m = owner_fb.clone();
                                    Some(
                                        h_flex()
                                            .id(("fb-row", i))
                                            .h(row_h)
                                            .px_2()
                                            .items_center()
                                            .cursor_text()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_size(code_size)
                                            .line_height(row_h)
                                            .when_some(fb_bg, |e, c| e.bg(c))
                                            .when_some(fb_fg, |e, c| e.text_color(c))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, w, cx| {
                                                    cx.stop_propagation();
                                                    let rel = if disp_len == 0 {
                                                        0
                                                    } else {
                                                        let raw_ix = match layout_down
                                                            .index_for_position(ev.position)
                                                        {
                                                            Ok(k) | Err(k) => k,
                                                        };
                                                        clamp_char_boundary(&disp_owned, raw_ix)
                                                    };
                                                    let pt = DiffPoint {
                                                        line_idx: i,
                                                        byte_offset: rel,
                                                    };
                                                    let _ = o_d.update(cx, |v, cx| {
                                                        if let Some(p) = &mut v.git {
                                                            w.focus(&p.layout.detail_focus, cx);
                                                            let fs =
                                                                &mut p.detail.patch.fallback_sel;
                                                            fs.selected_line = Some(i);
                                                            if ev.click_count >= 3 {
                                                                fs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: 0,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: disp_len,
                                                                    },
                                                                ));
                                                                fs.dragging = false;
                                                            } else if ev.click_count == 2 {
                                                                let wr =
                                                                    word_range_at(&disp_owned, rel);
                                                                fs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.start,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.end,
                                                                    },
                                                                ));
                                                                fs.dragging = false;
                                                            } else if ev.modifiers.shift {
                                                                let anchor = fs
                                                                    .selection
                                                                    .map(|(a, _)| a)
                                                                    .unwrap_or(pt);
                                                                fs.selection = Some((anchor, pt));
                                                                fs.dragging = true;
                                                            } else {
                                                                fs.selection = Some((pt, pt));
                                                                fs.dragging = true;
                                                            }
                                                            cx.notify();
                                                        }
                                                    });
                                                },
                                            )
                                            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                                                let dragging = o_m.upgrade().is_some_and(|v| {
                                                    v.read(cx).git.as_ref().is_some_and(|p| {
                                                        p.detail.patch.fallback_sel.dragging
                                                    })
                                                });
                                                if !dragging {
                                                    return;
                                                }
                                                if ev.pressed_button != Some(MouseButton::Left) {
                                                    let _ =
                                                        o_m.update(cx, |v, cx| v.end_diff_drag(cx));
                                                    return;
                                                }
                                                let rel = if disp_len == 0 {
                                                    0
                                                } else {
                                                    let raw_ix = match layout_move
                                                        .index_for_position(ev.position)
                                                    {
                                                        Ok(k) | Err(k) => k,
                                                    };
                                                    raw_ix.min(disp_len)
                                                };
                                                let pt = DiffPoint {
                                                    line_idx: i,
                                                    byte_offset: rel,
                                                };
                                                let _ = o_m.update(cx, |v, cx| {
                                                    if let Some(p) = &mut v.git {
                                                        let fs = &mut p.detail.patch.fallback_sel;
                                                        if let Some((_, focus)) = &mut fs.selection
                                                            && *focus != pt
                                                        {
                                                            *focus = pt;
                                                            cx.notify();
                                                        }
                                                    }
                                                });
                                            })
                                            .child(div().whitespace_nowrap().child(styled)),
                                    )
                                })
                                .collect()
                        }),
                    )
                    .flex_1()
                    .min_h_0(),
                );
        }
        let versions = if file.side == Side::Conflict {
            patch.note.clone()
        } else {
            let (l, r) = captions(&file.side);
            format!("{l}  →  {r}")
        };
        let marker = DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style);
        let owner_marker = cx.weak_entity();
        let co_rel = p.query.checkout.relative_path.display().to_string();
        let cur_file_path = file.path.display().to_string();
        let cur_side_key = side_key(&file.side);
        let checkout_notes: Vec<gitspace_workspace::GitLineAnnotation> = p
            .annotations
            .items
            .iter()
            .filter(|n| n.checkout_rel == co_rel)
            .cloned()
            .collect();
        // 严格按 side_key 隔离，避免工作区批注串到暂存区或历史提交差异视图。
        let file_notes: Vec<gitspace_workspace::GitLineAnnotation> = checkout_notes
            .iter()
            .filter(|n| n.file_path == cur_file_path && n.side_key == cur_side_key)
            .cloned()
            .collect();
        let (old_side_raw, new_side_raw) = if !file_notes.is_empty() && !patch.hunk_only {
            patch.anchor_sides_cached()
        } else {
            (Arc::new(Vec::new()), Arc::new(Vec::new()))
        };
        let old_refs: Vec<&str> = old_side_raw.iter().map(String::as_str).collect();
        let new_refs: Vec<&str> = new_side_raw.iter().map(String::as_str).collect();
        let compute_anchor = |note: &gitspace_workspace::GitLineAnnotation| -> AnchorStatus {
            let side_lines = if note.left { &old_refs } else { &new_refs };
            if side_lines.is_empty() {
                return AnchorStatus::Exact(note.line_no);
            }
            if !note.line_text.is_empty() {
                relocate_anchor(
                    note.line_no,
                    &note.line_text,
                    note.context_before.as_deref(),
                    note.context_after.as_deref(),
                    side_lines,
                )
            } else {
                // 兼容 v1 批注（无 line_text）：按 snippet 去首尾空白进行保守唯一匹配。
                let sn = note.snippet.trim();
                if sn.is_empty() {
                    return AnchorStatus::Exact(note.line_no);
                }
                if note.line_no >= 1
                    && note.line_no <= side_lines.len()
                    && side_lines[note.line_no - 1].trim() == sn
                {
                    return AnchorStatus::Exact(note.line_no);
                }
                let mut hits = side_lines
                    .iter()
                    .enumerate()
                    .filter_map(|(i, l)| (l.trim() == sn).then_some(i + 1));
                match (hits.next(), hits.next()) {
                    (Some(at), None) => AnchorStatus::Shifted(at),
                    _ => AnchorStatus::Orphaned,
                }
            }
        };
        let file_note_statuses: Vec<(gitspace_workspace::GitLineAnnotation, AnchorStatus)> =
            file_notes
                .iter()
                .map(|n| (n.clone(), compute_anchor(n)))
                .collect();
        let open_note_count = file_notes.iter().filter(|n| !n.resolved).count();
        let mut anno_map_raw: BTreeMap<(bool, usize), (bool, usize)> = BTreeMap::new();
        for (n, status) in &file_note_statuses {
            let Some(ln) = (match status {
                AnchorStatus::Exact(at) | AnchorStatus::Shifted(at) => Some(*at),
                AnchorStatus::Orphaned => None,
            }) else {
                continue;
            };
            let entry = anno_map_raw.entry((n.left, ln)).or_insert((false, 0));
            entry.0 |= !n.resolved;
            entry.1 += 1;
        }
        let anno_map = Arc::new(anno_map_raw);
        let quick_anno_target = patch.default_annotation_target();
        let quick_anno_label = match &patch.selected_line {
            _ if patch.has_selection() => "批注选中代码".to_owned(),
            Some(sel) => format!("写批注 L{}", sel.line_no),
            None => "写批注".to_owned(),
        };
        let quick_fp = cur_file_path.clone();
        let quick_sk = cur_side_key.clone();
        let has_sel = patch.has_selection();
        let sel_line_count = if has_sel {
            patch.selected_line_count()
        } else {
            0
        };
        let copy_sel_label = if sel_line_count > 1 {
            format!("复制选中 ({sel_line_count} 行)")
        } else {
            "复制选中".to_owned()
        };

        let show_gutter_check = p.mode == GitMode::Changes && (patch.can_hunk || patch.can_unstage);
        let checked_count = patch.gutter_selected.len();
        let changes_mode_flag = p.mode == GitMode::Changes;
        let current_row_for_reload = p.detail.row;
        let owner_more = cx.weak_entity();
        panel = panel.child(
            h_flex()
                .px_3()
                .h(px(30.))
                .flex_shrink_0()
                .gap_1()
                .overflow_hidden()
                .bg(cx.theme().muted.opacity(0.6))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .id("diff-from")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(versions),
                )
                .when(patch.hunk_only, |bar| {
                    let note_tip = patch.note.clone();
                    bar.child(
                        div()
                            .id("diff-hunk-only-badge")
                            .flex_shrink_0()
                            .tooltip(move |w, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(note_tip.clone())
                                    .build(w, cx)
                            })
                            .child(shell::badge("大文件", shell::Tone::Neutral, cx)),
                    )
                })
                .when(has_sel, |bar| {
                    bar.child(
                        Button::new("diff-copy-sel")
                            .xsmall()
                            .primary()
                            .icon(shell::icon("copy").size(px(12.)))
                            .label(copy_sel_label.clone())
                            .tooltip("复制当前选中内容   ⌘C")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.copy_diff_selection(false, cx);
                            })),
                    )
                })
                .child(
                    shell::tool("diff-find-toggle", "search", "差异内查找   ⌘F")
                        .xsmall()
                        .when(p.diff_find.open, Button::primary)
                        .on_click(cx.listener(|v, _, w, cx| {
                            if v.git.as_ref().is_some_and(|p| p.diff_find.open) {
                                v.close_diff_find(w, cx);
                            } else {
                                v.open_diff_find(w, cx);
                            }
                        })),
                )
                .when_some(quick_anno_target, |bar, tgt| {
                    bar.child(
                        Button::new("diff-add-note")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("file-pen-line").size(px(12.)))
                            .tooltip(quick_anno_label.clone())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_line_annotation_dialog(
                                    quick_fp.clone(),
                                    quick_sk.clone(),
                                    tgt.left,
                                    tgt.line_no,
                                    tgt.snippet.clone(),
                                    None,
                                    w,
                                    cx,
                                );
                            })),
                    )
                })
                .child(
                    Button::new("diff-toggle-notes")
                        .xsmall()
                        .when(p.annotations.open, Button::primary)
                        .when(!p.annotations.open, Button::ghost)
                        .icon(shell::icon("list-checks").size(px(12.)))
                        .label(if open_note_count > 0 {
                            format!("批注 {open_note_count}")
                        } else {
                            "批注".to_owned()
                        })
                        .tooltip("展开或收起代码批注侧栏")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.annotations.open = !p.annotations.open;
                                p.detail.patch.layout = None;
                                cx.notify();
                            }
                        })),
                )
                .when(
                    file.side != Side::New
                        && file.code != 'D'
                        && patch
                            .diff
                            .as_ref()
                            .is_some_and(|c| c.0.iter().any(|l| l.new.is_some())),
                    |bar| {
                        let cp_active = p.checkpoints.active_diff.is_some();
                        bar.child(
                            Button::new("annotate")
                                .xsmall()
                                .when(patch.annotate && !cp_active, Button::primary)
                                .when(!patch.annotate || cp_active, Button::ghost)
                                .icon(shell::icon("user-round-search"))
                                .label("Blame")
                                .tooltip(if cp_active {
                                    "检查点对比暂不支持逐行 Blame"
                                } else {
                                    "显示或隐藏逐行提交信息（Blame），悬停看详情、点击跳提交"
                                })
                                .disabled(self.git_busy() || cp_active)
                                .on_click(cx.listener(|v, _, w, cx| v.toggle_origins(w, cx))),
                        )
                    },
                )
                .when(file.side != Side::New, |bar| {
                    let hist_path = file.path.clone();
                    bar.child(
                        Button::new("diff-file-history")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("file-clock"))
                            .tooltip("查看此文件的完整提交历史（追踪重命名）")
                            .disabled(self.git_busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.search_file_history(&hist_path, w, cx);
                            })),
                    )
                })
                .when(
                    file.side == Side::Conflict && p.mode == GitMode::Changes,
                    |bar| {
                        let p_ours = file.path.clone();
                        let p_theirs = file.path.clone();
                        let p_edit = file.path.clone();
                        bar.child(
                            Button::new("conflict-ours")
                                .xsmall()
                                .outline()
                                .label("采用当前侧")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.resolve_conflict_side(p_ours.clone(), "ours", w, cx);
                                })),
                        )
                        .child(
                            Button::new("conflict-theirs")
                                .xsmall()
                                .outline()
                                .label("采用对方侧")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.resolve_conflict_side(p_theirs.clone(), "theirs", w, cx);
                                })),
                        )
                        .child(
                            Button::new("conflict-edit")
                                .xsmall()
                                .primary()
                                .label("手工编辑冲突")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_conflict_editor(p_edit.clone(), w, cx);
                                })),
                        )
                    },
                )
                .child(
                    Button::new("diff-ignore-ws")
                        .xsmall()
                        .when(p.layout.ignore_ws, Button::primary)
                        .when(!p.layout.ignore_ws, Button::ghost)
                        .label("-w")
                        .tooltip("忽略空白字符差异 (-w)；开启后暂停分块/行级暂存与丢弃")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(p) = &mut v.git {
                                p.layout.ignore_ws = !p.layout.ignore_ws;
                                p.detail.patch.gutter_selected.clear();
                                p.detail.patch.gutter_last_line = None;
                            }
                            v.persist_ui_state(cx);
                            let cur_conflict = v
                                .git
                                .as_ref()
                                .map_or_else(ConflictView::default, |p| p.detail.patch.conflict);
                            if let Some(row) = current_row_for_reload {
                                v.load_patch(row, cur_conflict, w, cx);
                            } else {
                                cx.notify();
                            }
                        })),
                )
                .when(
                    !p.layout.full && !patch.hunk_only && patch.has_revealed(),
                    |bar| {
                        bar.child(
                            shell::tool(
                                "collapse-revealed",
                                "fold-vertical",
                                "收起已手动展开的上下文",
                            )
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.detail.patch.clear_revealed();
                                    cx.notify();
                                }
                            })),
                        )
                    },
                )
                .child(
                    shell::tool(
                        "layout-diff",
                        if split { "rows-2" } else { "columns-2" },
                        if split {
                            "切换统一差异"
                        } else {
                            "左右对比"
                        },
                    )
                    .xsmall()
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.layout.split = Some(!split);
                            p.detail.patch.clear_selection();
                            v.persist_ui_state(cx);
                            cx.notify();
                        }
                    })),
                )
                .when(!patch.hunk_only, |bar| {
                    bar.child(
                        shell::tool(
                            "full-diff",
                            if p.layout.full {
                                "fold-vertical"
                            } else {
                                "unfold-vertical"
                            },
                            "折叠或展开全部未修改行",
                        )
                        .xsmall()
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.layout.full = !p.layout.full;
                                p.detail.patch.clear_revealed();
                                p.detail.patch.layout = None;
                                v.persist_ui_state(cx);
                                cx.notify();
                            }
                        })),
                    )
                })
                .child(
                    shell::tool(
                        "wrap-diff",
                        if p.layout.wrap {
                            "text-wrap"
                        } else {
                            "move-horizontal"
                        },
                        "切换自动换行与水平滚动",
                    )
                    .xsmall()
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.layout.wrap = !p.layout.wrap;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }
                    })),
                )
                .child(
                    Button::new("diff-more-opts")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("sliders-horizontal").size(px(12.)))
                        .tooltip("更多差异选项（复制与增删标记样式）")
                        .dropdown_menu(move |mut menu, _, _| {
                            let o_all = owner_more.clone();
                            let o_diff = owner_more.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new("复制全部代码")
                                        .icon(shell::menu_icon("clipboard-copy"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o_all.update(cx, |v, cx| {
                                                v.copy_diff_all(cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("复制全部差异（含 +/-）")
                                        .icon(shell::menu_icon("file-diff"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o_diff.update(cx, |v, cx| {
                                                v.copy_diff_unified_all(cx);
                                            });
                                        }),
                                )
                                .separator();
                            for opt in [
                                DiffMarkerStyle::Both,
                                DiffMarkerStyle::ColorOnly,
                                DiffMarkerStyle::SignOnly,
                            ] {
                                let owner = owner_marker.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(opt.label())
                                        .checked(marker == opt)
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |v, cx| {
                                                v.ui_state.git_diff_marker_style =
                                                    opt.as_key().into();
                                                v.persist_ui_state(cx);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                ),
        );
        if show_gutter_check && checked_count > 0 {
            let checked_snapshot = patch.gutter_selected.clone();
            let r_stage = checked_snapshot.clone();
            let r_discard = checked_snapshot;
            panel = panel.child(
                h_flex()
                    .h(px(30.))
                    .px_2()
                    .gap_1p5()
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().primary.opacity(0.08))
                    .border_b_1()
                    .border_color(cx.theme().primary.opacity(0.28))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().primary)
                            .child(format!("已勾选 {checked_count} 行")),
                    )
                    .when(patch.can_hunk, |bar| {
                        let rs = r_stage.clone();
                        let rd = r_discard.clone();
                        bar.child(
                            Button::new("gutter-stage-lines")
                                .xsmall()
                                .primary()
                                .icon(shell::icon("plus").size(px(11.)))
                                .label("暂存已选行")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.run_partial_index_op(
                                        true,
                                        Selection::Lines(rs.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("gutter-discard-lines")
                                .xsmall()
                                .danger()
                                .icon(shell::icon("undo-2").size(px(11.)))
                                .label("丢弃已选行")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.confirm_discard_selection(
                                        Selection::Lines(rd.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(patch.can_unstage, |bar| {
                        let ru = r_stage.clone();
                        bar.child(
                            Button::new("gutter-unstage-lines")
                                .xsmall()
                                .primary()
                                .icon(shell::icon("minus").size(px(11.)))
                                .label("取消暂存已选行")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.run_partial_index_op(
                                        false,
                                        Selection::Lines(ru.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("gutter-clear-lines")
                            .xsmall()
                            .ghost()
                            .label("清空勾选")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.detail.patch.gutter_selected.clear();
                                    p.detail.patch.gutter_last_line = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        if p.diff_find.open {
            let match_count = p.diff_find.matches.len();
            let count_label = if match_count == 0 {
                "0 / 0".to_owned()
            } else {
                format!("{} / {match_count}", p.diff_find.cursor + 1)
            };
            panel = panel.child(
                h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_1p5()
                    .flex_shrink_0()
                    .items_center()
                    .bg(shell::pane_bg(cx))
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        shell::icon("search")
                            .size(px(13.))
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(&p.diff_find.input).xsmall()),
                    )
                    .child(
                        div()
                            .min_w(px(46.))
                            .text_center()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(count_label),
                    )
                    .child(
                        Button::new("diff-find-prev")
                            .xsmall()
                            .ghost()
                            .disabled(match_count == 0)
                            .icon(shell::icon("chevron-up").size(px(12.)))
                            .tooltip("上一处匹配   Shift+Enter")
                            .on_click(cx.listener(|v, _, _, cx| v.step_diff_find(false, cx))),
                    )
                    .child(
                        Button::new("diff-find-next")
                            .xsmall()
                            .ghost()
                            .disabled(match_count == 0)
                            .icon(shell::icon("chevron-down").size(px(12.)))
                            .tooltip("下一处匹配   Enter")
                            .on_click(cx.listener(|v, _, _, cx| v.step_diff_find(true, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        shell::tool("diff-find-close", "x", "关闭查找   Esc")
                            .xsmall()
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.close_diff_find(w, cx);
                            })),
                    ),
            );
        }
        let wide = !p.layout.wrap;
        let lang = syntax::Lang::from_path(&file.path);
        let syntax_on = self.ui_state.git_syntax_highlight;
        let code_size = cx.theme().mono_font_size;
        let code_px = f32::from(code_size).clamp(10.0, 20.0);
        let row_h = px((code_px * 1.65).round().max(18.0));
        let blame_w = if patch.annotate {
            BLAME_GUTTER_WIDTH
        } else {
            0.
        };
        let chk_w = if show_gutter_check { 22. } else { 0. };
        let width = px(
            ((patch.widest as f32 * (code_px * 0.64) + 220. + blame_w + chk_w)
                * if split { 2. } else { 1. })
            .min(1_000_000.),
        );
        let total_diff_lines = patch.diff.as_ref().map_or(0, |d| d.0.len());
        let anno_map_list = anno_map.clone();
        let fp_list = cur_file_path.clone();
        let sk_list = cur_side_key.clone();
        let busy_now = self.git_busy();
        let list = uniform_list(
            "git-patch",
            patch.rows.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = &v.git else { return vec![] };
                let patch = &p.detail.patch;
                let search_matches = p.diff_find.matches.as_slice();
                let search_cursor = p.diff_find.cursor;
                range
                    .filter_map(|i| {
                        let (prev_visible_oid, has_prev_visible) = match i
                            .checked_sub(1)
                            .and_then(|k| patch.rows.get(k))
                        {
                            Some(Row::Code(pl, pr)) => {
                                let prev_cell = if split {
                                    pr.as_ref()
                                } else {
                                    pl.as_ref().or(pr.as_ref())
                                };
                                let oid = prev_cell
                                    .and_then(|c| patch.diff.as_ref()?.0.get(c.index))
                                    .and_then(|l| l.new)
                                    .and_then(|n| patch.origins.get(n.checked_sub(1)?))
                                    .map(|o| &o.oid);
                                (oid, true)
                            }
                            Some(Row::Fold(..) | Row::HunkHeader { .. }) | None => (None, false),
                        };
                        let mut row = h_flex()
                            .h(row_h)
                            .w_full()
                            .when(wide, |e| e.min_w(width))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(code_size)
                            .line_height(row_h);
                        let mut line_target: Option<SelectedDiffLine> = None;
                        match patch.rows.get(i)? {
                            Row::HunkHeader {
                                hunk_id,
                                label,
                                added: h_add,
                                removed: h_rem,
                            } => {
                                let hid = *hunk_id;
                                row = row.child(
                                    h_flex()
                                        .w_full()
                                        .h_full()
                                        .pl_3()
                                        .pr_2()
                                        .gap_1p5()
                                        .items_center()
                                        .bg(cx.theme().muted.opacity(0.6))
                                        .border_y_1()
                                        .border_color(cx.theme().border.opacity(0.55))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(shell::icon("code").size(px(12.)).flex_shrink_0())
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .child(label.clone()),
                                        )
                                        .when(*h_add > 0 || *h_rem > 0, |hdr| {
                                            hdr.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(cx.theme().success)
                                                    .child(format!("+{h_add}")),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(cx.theme().danger)
                                                    .child(format!("−{h_rem}")),
                                            )
                                        })
                                        .when_some(hid, |hdr, h| {
                                            hdr.when(changes_mode_flag && patch.can_hunk, |hdr| {
                                                hdr.child(
                                                    Button::new(("hk-stage", i))
                                                        .xsmall()
                                                        .outline()
                                                        .label("暂存块")
                                                        .disabled(busy_now)
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                v.run_partial_index_op(
                                                                    true,
                                                                    Selection::Hunk(h),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("hk-discard", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("丢弃块")
                                                        .disabled(busy_now)
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                v.confirm_discard_selection(
                                                                    Selection::Hunk(h),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .when(changes_mode_flag && patch.can_unstage, |hdr| {
                                                hdr.child(
                                                    Button::new(("hk-unstage", i))
                                                        .xsmall()
                                                        .outline()
                                                        .label("取消暂存块")
                                                        .disabled(busy_now)
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                v.run_partial_index_op(
                                                                    false,
                                                                    Selection::Hunk(h),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("hk-copy", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(shell::icon("copy").size(px(11.)))
                                                    .tooltip("复制此变更块（含 +/-）")
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        v.copy_diff_hunk(h, cx);
                                                    })),
                                            )
                                        }),
                                );
                            }
                            Row::Fold(start, end) => {
                                let start = *start;
                                let end = *end;
                                let fold_cnt = end.saturating_sub(start);
                                if fold_cnt <= 25 {
                                    row = row.child(
                                        h_flex()
                                            .id(("fold", i))
                                            .size_full()
                                            .pl_3()
                                            .gap_2()
                                            .cursor_pointer()
                                            .bg(cx.theme().muted.opacity(0.7))
                                            .border_y_1()
                                            .border_color(cx.theme().border.opacity(0.6))
                                            .hover(|s| s.bg(cx.theme().list_hover))
                                            .text_color(cx.theme().muted_foreground)
                                            .text_xs()
                                            .child(shell::icon("unfold-vertical").size(px(13.)))
                                            .child(format!("展开 {fold_cnt} 行未更改代码"))
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(p) = &mut v.git {
                                                    p.detail.patch.reveal_range(start, end);
                                                    cx.notify();
                                                }
                                            })),
                                    );
                                } else {
                                    row = row.child(
                                        h_flex()
                                            .id(("fold-bar", i))
                                            .size_full()
                                            .px_2()
                                            .gap_1()
                                            .items_center()
                                            .bg(cx.theme().muted.opacity(0.7))
                                            .border_y_1()
                                            .border_color(cx.theme().border.opacity(0.6))
                                            .text_color(cx.theme().muted_foreground)
                                            .text_xs()
                                            .when(start > 0, |bar| {
                                                bar.child(
                                                    Button::new(("fold-down", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("↓ 展开上 20 行")
                                                        .on_click(cx.listener(
                                                            move |v, _, _, cx| {
                                                                if let Some(p) = &mut v.git {
                                                                    p.detail.patch.reveal_range(
                                                                        start,
                                                                        (start + 20).min(end),
                                                                    );
                                                                    cx.notify();
                                                                }
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("fold-all", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(
                                                        shell::icon("unfold-vertical")
                                                            .size(px(12.)),
                                                    )
                                                    .label(format!("展开全部 ({fold_cnt} 行)"))
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        if let Some(p) = &mut v.git {
                                                            p.detail.patch.reveal_range(start, end);
                                                            cx.notify();
                                                        }
                                                    })),
                                            )
                                            .when(end < total_diff_lines, |bar| {
                                                bar.child(
                                                    Button::new(("fold-up", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("↑ 展开下 20 行")
                                                        .on_click(cx.listener(
                                                            move |v, _, _, cx| {
                                                                if let Some(p) = &mut v.git {
                                                                    p.detail.patch.reveal_range(
                                                                        end.saturating_sub(20)
                                                                            .max(start),
                                                                        end,
                                                                    );
                                                                    cx.notify();
                                                                }
                                                            },
                                                        )),
                                                )
                                            }),
                                    );
                                }
                            }
                            Row::Code(l, r) if split => {
                                let owner = cx.weak_entity();
                                line_target = r.as_ref().or(l.as_ref()).and_then(|c| {
                                    let line = patch.diff.as_ref()?.0.get(c.index)?;
                                    let (left, line_no) = match line.new {
                                        Some(n) => (false, n),
                                        None => (true, line.old?),
                                    };
                                    Some(SelectedDiffLine {
                                        index: c.index,
                                        left,
                                        line_no,
                                        snippet: line.text.clone(),
                                    })
                                });
                                row = row
                                    .child(patch.cell(
                                        i,
                                        l.as_ref(),
                                        false,
                                        true,
                                        lang,
                                        syntax_on,
                                        show_gutter_check,
                                        changes_mode_flag,
                                        marker,
                                        prev_visible_oid,
                                        has_prev_visible,
                                        &anno_map_list,
                                        &fp_list,
                                        &sk_list,
                                        search_matches,
                                        search_cursor,
                                        &owner,
                                        cx,
                                    ))
                                    .child(patch.cell(
                                        i,
                                        r.as_ref(),
                                        true,
                                        true,
                                        lang,
                                        syntax_on,
                                        show_gutter_check,
                                        changes_mode_flag,
                                        marker,
                                        prev_visible_oid,
                                        has_prev_visible,
                                        &anno_map_list,
                                        &fp_list,
                                        &sk_list,
                                        search_matches,
                                        search_cursor,
                                        &owner,
                                        cx,
                                    ));
                            }
                            Row::Code(l, r) => {
                                let owner = cx.weak_entity();
                                let c_opt = l.as_ref().or(r.as_ref());
                                line_target = c_opt.and_then(|c| {
                                    let line = patch.diff.as_ref()?.0.get(c.index)?;
                                    let (left, line_no) = match line.new {
                                        Some(n) => (false, n),
                                        None => (true, line.old?),
                                    };
                                    Some(SelectedDiffLine {
                                        index: c.index,
                                        left,
                                        line_no,
                                        snippet: line.text.clone(),
                                    })
                                });
                                row = row.child(patch.cell(
                                    i,
                                    c_opt,
                                    false,
                                    false,
                                    lang,
                                    syntax_on,
                                    show_gutter_check,
                                    changes_mode_flag,
                                    marker,
                                    prev_visible_oid,
                                    has_prev_visible,
                                    &anno_map_list,
                                    &fp_list,
                                    &sk_list,
                                    search_matches,
                                    search_cursor,
                                    &owner,
                                    cx,
                                ))
                            }
                        }
                        let selected = match patch.rows.get(i)? {
                            Row::Code(l, r) => l
                                .as_ref()
                                .or(r.as_ref())
                                .and_then(|c| patch.diff.as_ref()?.0.get(c.index)?.hunk),
                            Row::Fold(..) | Row::HunkHeader { .. } => None,
                        };
                        let is_selected_line = line_target.as_ref().is_some_and(|t| {
                            patch
                                .selected_line
                                .as_ref()
                                .is_some_and(|sel| sel.index == t.index && sel.left == t.left)
                        });
                        let lt_click = line_target.clone();
                        let row = row
                            .id(("diff-row", i))
                            .when(is_selected_line, |r| r.bg(cx.theme().primary.opacity(0.08)))
                            .when_some(selected, |row, h| {
                                let active = patch
                                    .hunks
                                    .get(patch.cursor)
                                    .is_some_and(|(id, _)| *id == h);
                                row.border_l_2().border_color(if active {
                                    cx.theme().primary
                                } else {
                                    cx.theme().border
                                })
                            })
                            .when(
                                selected.is_none()
                                    && matches!(patch.rows.get(i), Some(Row::Code(..))),
                                |row| row.border_l_2().border_color(transparent_black()),
                            )
                            .when(line_target.is_some(), |row| {
                                row.cursor_pointer()
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(p) = &mut v.git {
                                            if let Some(h) = selected
                                                && let Some(pos) = p
                                                    .detail
                                                    .patch
                                                    .hunks
                                                    .iter()
                                                    .position(|(id, _)| *id == h)
                                            {
                                                p.detail.patch.cursor = pos;
                                            }
                                            p.detail.patch.selected_line = lt_click.clone();
                                            cx.notify();
                                        }
                                    }))
                            });
                        Some(row.into_any_element())
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.patch_scroll)
        .min_h_0()
        .flex_1()
        .when(wide, |e| {
            e.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        });
        if !p.annotations.open {
            return panel.child(list);
        }
        let scope_all = p.annotations.scope_all;
        let visible_notes: Vec<(gitspace_workspace::GitLineAnnotation, Option<AnchorStatus>)> =
            if scope_all {
                checkout_notes
                    .into_iter()
                    .map(|n| {
                        let st = (n.file_path == cur_file_path && n.side_key == cur_side_key)
                            .then(|| compute_anchor(&n));
                        (n, st)
                    })
                    .collect()
            } else {
                file_note_statuses
                    .into_iter()
                    .map(|(n, st)| (n, Some(st)))
                    .collect()
            };
        let sidebar = self.annotation_sidebar(p, visible_notes, cx);
        panel.child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(list)
                .child(sidebar),
        )
    }

    /// 预览模式与无差异时仍能查本检出的历史批注，不能用别的文件差异计算锚点。
    pub(in crate::preview) fn with_file_annotations(
        &self,
        p: &GitPage,
        panel: Div,
        cx: &Context<Self>,
    ) -> Div {
        let current = if p.mode == GitMode::Files {
            p.repo_files.selected.as_deref()
        } else {
            p.detail
                .row
                .and_then(|i| p.detail.files.get(i))
                .map(|ch| ch.path.as_path())
        };
        let checkout = p.query.checkout.relative_path.to_string_lossy();
        let mut outer = v_flex().flex_1().min_w_0().min_h_0();
        let toggle = Button::new("file-notes-toggle")
            .xsmall()
            .ghost()
            .icon(shell::icon("file-pen-line"))
            .label(if p.annotations.open {
                "收起批注"
            } else {
                "代码批注"
            })
            .on_click(cx.listener(|v, _, _, cx| {
                if let Some(p) = &mut v.git {
                    p.annotations.open = !p.annotations.open;
                    if p.mode != GitMode::Files && p.detail.row.is_none() {
                        p.annotations.scope_all = true;
                    }
                    cx.notify();
                }
            }));
        outer = outer.child(h_flex().px_2().py_1().justify_end().child(toggle));
        if !p.annotations.open {
            return outer.child(panel);
        }
        let notes = p
            .annotations
            .items
            .iter()
            .filter(|n| {
                n.checkout_rel == checkout
                    && (p.annotations.scope_all
                        || current.is_some_and(|path| path == Path::new(&n.file_path)))
            })
            .cloned()
            .map(|n| (n, None))
            .collect();
        outer.child(
            h_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(panel)
                .child(self.annotation_sidebar(p, notes, cx)),
        )
    }

    /// 差异与文件预览共用批注栏。文件筛选不改变行级锚点和受管审阅记录。
    pub(in crate::preview) fn annotation_sidebar(
        &self,
        p: &GitPage,
        mut visible_notes: Vec<(gitspace_workspace::GitLineAnnotation, Option<AnchorStatus>)>,
        cx: &Context<Self>,
    ) -> Div {
        let patch = &p.detail.patch;
        let scope_all = p.annotations.scope_all;
        let linked_req_badge = p
            .annotations
            .managed_req_id
            .as_ref()
            .map(|id| (id.clone(), true))
            .or_else(|| {
                self.find_linked_requirement(&p.snapshot.checkout, &p.snapshot.head)
                    .map(|(id, _, _, _)| (id, false))
            });
        let query = p.annotations.filter.read(cx).value().trim().to_lowercase();
        let status = p.annotations.status;
        visible_notes.retain(|(n, _)| {
            (status == 0 || (status == 1 && !n.resolved) || (status == 2 && n.resolved))
                && (query.is_empty()
                    || [&n.file_path, &n.snippet, &n.body]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&query)))
        });
        let side_label_for = |sk: &str| -> String {
            match sk {
                key if key.starts_with("file:") => "仓库文件".into(),
                "working" => "工作区".into(),
                "index" => "暂存区".into(),
                "new" => "未跟踪".into(),
                "conflict" => "冲突".into(),
                other => other
                    .strip_prefix("commit:")
                    .map(|s| format!("提交 {s}"))
                    .unwrap_or_else(|| other.to_owned()),
            }
        };
        let cur_sel_anchor = patch.selected_line.as_ref().and_then(|sel| {
            patch
                .anchor_context_for_line(sel.left, sel.line_no)
                .map(|(lt, cb, ca)| (sel.left, sel.line_no, lt, cb, ca))
        });
        let note_count = visible_notes.len();
        let mut notes_list = v_flex()
            .id("diff-anno-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_2();
        if visible_notes.is_empty() {
            notes_list = notes_list.child(shell::empty(
                "file-pen-line",
                if !query.is_empty() || status != 0 {
                    "没有匹配的批注"
                } else {
                    "暂无代码批注"
                },
                "可选中代码后右键添加批注，或清空筛选条件查看全部。",
                cx,
            ));
        } else {
            const MAX_VISIBLE_NOTES: usize = 100;
            let total_notes = visible_notes.len();
            for (ni, (note, anchor_status)) in visible_notes
                .into_iter()
                .take(MAX_VISIBLE_NOTES)
                .enumerate()
            {
                let target_line_no = match anchor_status {
                    Some(AnchorStatus::Exact(at) | AnchorStatus::Shifted(at)) => at,
                    _ => note.line_no,
                };
                let n_jump = note.clone();
                let n_edit = note.clone();
                let id_toggle = note.id;
                let id_del = note.id;
                let id_reanchor = note.id;
                let resolved = note.resolved;
                let side_lbl = if note.left { "旧" } else { "新" };
                let file_short = Path::new(&note.file_path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| note.file_path.clone());
                let shift_update = match anchor_status {
                    Some(AnchorStatus::Shifted(new_ln)) => patch
                        .anchor_context_for_line(note.left, new_ln)
                        .map(|(lt, cb, ca)| (note.left, new_ln, lt, cb, ca)),
                    _ => None,
                };
                let orphan_reanchor = matches!(anchor_status, Some(AnchorStatus::Orphaned))
                    .then(|| cur_sel_anchor.clone())
                    .flatten();
                notes_list = notes_list.child(
                    v_flex()
                        .id(("diff-anno-card", ni))
                        .p_2()
                        .gap_1p5()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if resolved {
                            cx.theme().border.opacity(0.6)
                        } else if matches!(anchor_status, Some(AnchorStatus::Orphaned)) {
                            cx.theme().danger.opacity(0.55)
                        } else {
                            cx.theme().warning.opacity(0.45)
                        })
                        .bg(shell::pane_bg(cx))
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .id(("diff-anno-jump", ni))
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .cursor_pointer()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(cx.theme().primary)
                                        .child(format!(
                                            "{file_short}:L{} ({side_lbl})",
                                            note.line_no
                                        ))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.jump_to_annotation(
                                                n_jump.clone(),
                                                target_line_no,
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(shell::badge(
                                    if resolved { "已解决" } else { "待处理" },
                                    if resolved {
                                        shell::Tone::Success
                                    } else {
                                        shell::Tone::Warning
                                    },
                                    cx,
                                )),
                        )
                        .when(
                            scope_all
                                || note.linked_note_id.is_some()
                                || note.sync_state
                                    != gitspace_workspace::AnnotationSyncState::LocalOnly
                                || matches!(
                                    anchor_status,
                                    Some(AnchorStatus::Shifted(_) | AnchorStatus::Orphaned)
                                ),
                            |card| {
                                let sync_state = note.sync_state;
                                let sync_err_tip = note.sync_error.clone();
                                let id_retry = note.id;
                                card.child(
                                    h_flex()
                                        .gap_1()
                                        .flex_wrap()
                                        .items_center()
                                        .when(scope_all, |row| {
                                            row.child(shell::badge(
                                                side_label_for(&note.side_key),
                                                shell::Tone::Neutral,
                                                cx,
                                            ))
                                        })
                                        .when(
                                            note.linked_note_id.is_some()
                                                && sync_state
                                                    == gitspace_workspace::AnnotationSyncState::Synced,
                                            |row| {
                                                row.child(shell::badge(
                                                    "已同步需求审阅",
                                                    shell::Tone::Primary,
                                                    cx,
                                                ))
                                            },
                                        )
                                        .when(
                                            sync_state
                                                == gitspace_workspace::AnnotationSyncState::Pending,
                                            |row| {
                                                row.child(shell::badge(
                                                    "同步中",
                                                    shell::Tone::Warning,
                                                    cx,
                                                ))
                                                .child(
                                                    Button::new(("anno-retry-p", ni))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("重试同步")
                                                        .on_click(cx.listener(move |v, _, w, cx| {
                                                            v.retry_annotation_sync(id_retry, w, cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when(
                                            sync_state
                                                == gitspace_workspace::AnnotationSyncState::Failed,
                                            |row| {
                                                let tip = sync_err_tip
                                                    .clone()
                                                    .unwrap_or_else(|| "同步失败".into());
                                                row.child(shell::badge(
                                                    "同步失败",
                                                    shell::Tone::Danger,
                                                    cx,
                                                ))
                                                .child(
                                                    Button::new(("anno-retry-f", ni))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("重试同步")
                                                        .tooltip(tip)
                                                        .on_click(cx.listener(move |v, _, w, cx| {
                                                            v.retry_annotation_sync(id_retry, w, cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when(
                                            sync_state
                                                == gitspace_workspace::AnnotationSyncState::Diverged,
                                            |row| {
                                                let tip = sync_err_tip
                                                    .clone()
                                                    .unwrap_or_else(|| "本地与官方审阅文档分歧".into());
                                                row.child(shell::badge(
                                                    "已分歧",
                                                    shell::Tone::Danger,
                                                    cx,
                                                ))
                                                .child(
                                                    Button::new(("anno-recover", ni))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("备份并重置审阅文档")
                                                        .tooltip(tip)
                                                        .on_click(cx.listener(move |v, _, w, cx| {
                                                            v.recover_review_notes(w, cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when_some(anchor_status, |row, st| match st {
                                            AnchorStatus::Exact(_) => row,
                                            AnchorStatus::Shifted(new_ln) => {
                                                let upd = shift_update.clone();
                                                row.child(shell::badge(
                                                    format!("已偏移 → L{new_ln}"),
                                                    shell::Tone::Warning,
                                                    cx,
                                                ))
                                                .when_some(upd, |r, (lf, ln, lt, cb, ca)| {
                                                    r.child(
                                                        Button::new(("anno-reanchor-s", ni))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("更新锚点")
                                                            .on_click(cx.listener(
                                                                move |v, _, _, cx| {
                                                                    v.reanchor_annotation(
                                                                        id_reanchor,
                                                                        lf,
                                                                        ln,
                                                                        lt.clone(),
                                                                        cb.clone(),
                                                                        ca.clone(),
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                            }
                                            AnchorStatus::Orphaned => {
                                                let upd = orphan_reanchor.clone();
                                                row.child(shell::badge(
                                                    "位置已失效",
                                                    shell::Tone::Danger,
                                                    cx,
                                                ))
                                                .when_some(upd, |r, (lf, ln, lt, cb, ca)| {
                                                    r.child(
                                                        Button::new(("anno-reanchor-o", ni))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("重锚到选中行")
                                                            .on_click(cx.listener(
                                                                move |v, _, _, cx| {
                                                                    v.reanchor_annotation(
                                                                        id_reanchor,
                                                                        lf,
                                                                        ln,
                                                                        lt.clone(),
                                                                        cb.clone(),
                                                                        ca.clone(),
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                            }
                                        }),
                                )
                            },
                        )
                        .when(!note.snippet.is_empty(), |card| {
                            card.child(
                                div()
                                    .px_1p5()
                                    .py_1()
                                    .rounded(px(4.))
                                    .bg(cx.theme().muted.opacity(0.5))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(note.snippet.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .whitespace_normal()
                                .text_color(cx.theme().foreground)
                                .child(note.body.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(note.created_at.clone()),
                                )
                                .child(
                                    Button::new(("anno-edit", ni))
                                        .xsmall()
                                        .ghost()
                                        .label("编辑")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.open_line_annotation_dialog(
                                                n_edit.file_path.clone(),
                                                n_edit.side_key.clone(),
                                                n_edit.left,
                                                n_edit.line_no,
                                                n_edit.snippet.clone(),
                                                Some(n_edit.clone()),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(("anno-resolve", ni))
                                        .xsmall()
                                        .ghost()
                                        .label(if resolved { "重开" } else { "解决" })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.toggle_annotation_resolved(id_toggle, w, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("anno-del", ni))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("trash").size(px(11.)))
                                        .tooltip("删除批注")
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.delete_annotation(id_del, cx);
                                        })),
                                ),
                        ),
                );
            }
            if total_notes > MAX_VISIBLE_NOTES {
                notes_list = notes_list.child(
                    div()
                        .py_2()
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "仅展示前 {MAX_VISIBLE_NOTES} 项（共 {total_notes} 项），请使用筛选收窄"
                        )),
                );
            }
        }
        v_flex()
            .w(px(290.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar.opacity(0.5))
            .child(
                h_flex()
                    .h(px(34.))
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(shell::title("代码批注"))
                    .child(div().flex_1())
                    .child(
                        Button::new("anno-copy-md")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("copy").size(px(12.)))
                            .tooltip("复制未解决批注为 Markdown")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.copy_open_annotations_markdown(cx);
                            })),
                    )
                    .child(
                        shell::tool("anno-close", "x", "收起批注栏")
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.annotations.open = false;
                                    p.detail.patch.layout = None;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when_some(linked_req_badge, |side, (req_id, managed)| {
                side.child(
                    div()
                        .px_2()
                        .py_1()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.4))
                        .child(shell::badge(
                            if managed {
                                format!("同步需求 {req_id} · review-notes.md")
                            } else {
                                format!("关联需求 {req_id} · 本地批注")
                            },
                            if managed {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                )
            })
            .child(
                h_flex()
                    .px_2()
                    .py_1p5()
                    .gap_1()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.5))
                    .child({
                        let owner = cx.weak_entity();
                        shell::segmented_bar(
                            "anno-scope-seg",
                            &["当前文件", "全仓批注", "仓库文件"],
                            if p.annotations.browse_paths {
                                2
                            } else {
                                usize::from(scope_all)
                            },
                            move |ix, w, cx| {
                                let all = ix != 0;
                                let _ = owner.update(cx, |v, cx| {
                                    if let Some(p) = &mut v.git {
                                        p.annotations.scope_all = all;
                                        p.annotations.browse_paths = ix == 2;
                                        if ix == 2 {
                                            v.request_repo_files(w, cx);
                                        }
                                        cx.notify();
                                    }
                                });
                            },
                        )
                    }),
            )
            .child(
                div().px_2().py_1().child(
                    Input::new(&p.annotations.filter)
                        .small()
                        .cleanable(true)
                        .prefix(shell::icon("search")),
                ),
            )
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .child({
                        let owner = cx.weak_entity();
                        shell::segmented_bar(
                            "annotation-status",
                            &["全部", "未解决", "已解决"],
                            status,
                            move |i, _, cx| {
                                let _ = owner.update(cx, |v, cx| {
                                    if let Some(p) = &mut v.git {
                                        p.annotations.status = i;
                                        cx.notify();
                                    }
                                });
                            },
                        )
                    })
                    .child(shell::count_badge(note_count, cx)),
            )
            .when(p.annotations.browse_paths, |col| {
                col.child(self.annotation_files(p, &query, cx))
            })
            .child(notes_list)
    }

    /// 按需读取既有版本树，附上本地新增路径。只渲染窗口内的文件行。
    pub(in crate::preview) fn annotation_files(
        &self,
        p: &GitPage,
        query: &str,
        cx: &Context<Self>,
    ) -> Div {
        let co = p.query.checkout.relative_path.to_string_lossy();
        let mut counts = BTreeMap::<PathBuf, usize>::new();
        for n in &p.annotations.items {
            if n.checkout_rel == co
                && match p.annotations.status {
                    1 => !n.resolved,
                    2 => n.resolved,
                    _ => true,
                }
            {
                *counts.entry(PathBuf::from(&n.file_path)).or_default() += 1;
            }
        }
        let files = p.repo_files.all.clone();
        let mut extra = BTreeMap::new();
        if p.mode == GitMode::Changes {
            for (row, c) in p.detail.files.iter().enumerate() {
                extra.entry(c.path.clone()).or_insert(row);
            }
        }
        let matches = |path: &Path| {
            (query.is_empty() || path.to_string_lossy().to_lowercase().contains(query))
                && (p.annotations.status == 0 || counts.contains_key(path))
        };
        let indices: Vec<_> = files
            .iter()
            .enumerate()
            .filter_map(|(i, path)| {
                if matches(path) && !extra.contains_key(path) {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();
        let changes: Vec<_> = extra
            .into_iter()
            .filter(|(path, _)| matches(path))
            .collect();
        let total = indices.len() + changes.len();
        let checkout = p.query.checkout.clone();
        let title = if p.repo_files.loaded {
            format!("文件 {total} · 点按预览")
        } else {
            "正在读取仓库文件…".to_owned()
        };
        v_flex()
            .h(px(160.))
            .min_h_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .child(
                uniform_list(
                    "annotation-files",
                    total,
                    cx.processor(move |_, range: Range<usize>, _, cx| {
                        range
                            .filter_map(|i| {
                                let (path, change) = if let Some((path, row)) = changes.get(i) {
                                    (path.clone(), Some(*row))
                                } else {
                                    (
                                        files
                                            .get(*indices.get(i.checked_sub(changes.len())?)?)?
                                            .clone(),
                                        None,
                                    )
                                };
                                let count = counts.get(&path).copied().unwrap_or(0);
                                let co = checkout.clone();
                                Some(
                                    h_flex()
                                        .id(("note-file", i))
                                        .px_2()
                                        .gap_1()
                                        .h(px(25.))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(cx.theme().list_hover))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .text_xs()
                                                .child(path.display().to_string()),
                                        )
                                        .when(count > 0, |r| r.child(shell::count_badge(count, cx)))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            let Some(p) = &mut v.git else { return };
                                            if p.query.checkout != co {
                                                return;
                                            }
                                            p.annotations.browse_paths = false;
                                            p.annotations.scope_all = false;
                                            if let Some(row) = change {
                                                if p.detail
                                                    .files
                                                    .get(row)
                                                    .is_some_and(|f| f.path == path)
                                                {
                                                    v.git_patch(row, w, cx);
                                                }
                                            } else {
                                                v.open_in_repo_files(path.clone(), w, cx);
                                            }
                                            cx.notify();
                                        }))
                                        .into_any_element(),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
    }
}
