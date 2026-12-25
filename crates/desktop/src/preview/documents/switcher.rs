//! `⌘P` 文档快速切换器（支持标题/别名/ID/路径/标签模糊匹配、`@` 跳大纲、`#` 筛标签）。

use super::*;
use gpui_kit::component::input::Input;

/// 切换器候选项。
#[derive(Clone, Debug)]
enum SwitcherTarget {
    Doc(String),
    Heading(String),
}

/// 切换器渲染行。
#[derive(Clone, Debug)]
struct SwitcherRow {
    target: SwitcherTarget,
    title: String,
    subtitle: String,
    badge: String,
}

impl WorkspacePreview {
    /// 打开 `⌘P` 文档快速切换器弹窗。
    pub(in crate::preview) fn open_doc_switcher(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if w.has_active_dialog(cx) {
            return;
        }
        let Some(desk) = &self.desk else { return };
        let input = cx.new(|cx| {
            InputState::new(w, cx).placeholder("输入关键词跳转文档，@ 跳当前大纲，# 按标签筛选…")
        });
        let library = desk.opened.shelf.library.clone();
        // 去重最近访问栈，保留最近顺序。
        let mut recent_seen = BTreeSet::new();
        let mut recent = Vec::new();
        for rid in desk.back_stack.iter().rev() {
            if recent_seen.insert(rid.clone()) {
                recent.push(rid.clone());
            }
        }
        let active_outline = desk
            .page()
            .map(|p| p.document.outline.clone())
            .unwrap_or_default();
        let selected_idx = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let last_rows: std::rc::Rc<std::cell::RefCell<Vec<SwitcherTarget>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let owner = cx.weak_entity();
        let sub_in = input.clone();
        let sel_sub = selected_idx.clone();
        let rows_sub = last_rows.clone();
        let o_enter = owner.clone();
        let _keep_alive =
            cx.subscribe_in(
                &sub_in,
                w,
                move |_, _, event: &InputEvent, w, cx| match event {
                    InputEvent::Change => {
                        sel_sub.set(0);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        let targets = rows_sub.borrow();
                        let target = targets
                            .get(sel_sub.get())
                            .or_else(|| targets.first())
                            .cloned();
                        drop(targets);
                        if let Some(target) = target {
                            w.close_dialog(cx);
                            let _ = o_enter.update(cx, |v, cx| match target {
                                SwitcherTarget::Doc(id) => v.select_page(&id, w, cx),
                                SwitcherTarget::Heading(slug) => {
                                    let dark = cx.theme().is_dark();
                                    if let Some(d) = &mut v.desk {
                                        d.scroll_to_heading(&slug, dark);
                                        cx.notify();
                                    }
                                }
                            });
                        }
                    }
                    _ => {}
                },
            );
        let sub_holder = std::rc::Rc::new(_keep_alive);
        let focus_after = input.clone();
        let sel_render = selected_idx.clone();
        let rows_render = last_rows.clone();
        let list_scroll = ScrollHandle::new();
        let scroll_render = list_scroll.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let _keep = &sub_holder;
            let raw_q = input.read(cx).value().to_string();
            let q = raw_q.trim();
            let mut rows: Vec<SwitcherRow> = Vec::new();
            if let Some(sec_q) = q.strip_prefix('@') {
                let needle = sec_q.trim().to_lowercase();
                for h in &active_outline {
                    if needle.is_empty() || h.text.to_lowercase().contains(&needle) {
                        rows.push(SwitcherRow {
                            target: SwitcherTarget::Heading(h.slug.clone()),
                            title: h.text.clone(),
                            subtitle: format!("第 {} 行", h.line),
                            badge: format!("H{}", h.depth),
                        });
                    }
                }
            } else if let Some(tag_q) = q.strip_prefix('#') {
                let needle = tag_q.trim().to_lowercase();
                for pg in library.pages.values() {
                    let matched = pg.document.tags.iter().any(|t| {
                        let tl = t.to_lowercase();
                        needle.is_empty() || tl.contains(&needle)
                    });
                    if matched {
                        rows.push(SwitcherRow {
                            target: SwitcherTarget::Doc(pg.document.key.id.clone()),
                            title: pg.document.title.clone(),
                            subtitle: pg.document.tags.join("、"),
                            badge: pg.document.origin.label().into(),
                        });
                    }
                }
            } else if q.is_empty() {
                for rid in &recent {
                    if let Some(pg) = library.pages.get(rid) {
                        rows.push(SwitcherRow {
                            target: SwitcherTarget::Doc(pg.document.key.id.clone()),
                            title: pg.document.title.clone(),
                            subtitle: pg.document.key.id.clone(),
                            badge: "最近".into(),
                        });
                    }
                }
                for pg in library.pages.values().take(40) {
                    if recent_seen.contains(&pg.document.key.id) {
                        continue;
                    }
                    rows.push(SwitcherRow {
                        target: SwitcherTarget::Doc(pg.document.key.id.clone()),
                        title: pg.document.title.clone(),
                        subtitle: strip_project_prefix(&pg.path)
                            .unwrap_or(&pg.path)
                            .display()
                            .to_string(),
                        badge: pg.document.origin.label().into(),
                    });
                }
            } else {
                let needle = q.to_lowercase();
                let mut scored: Vec<(i32, SwitcherRow)> = Vec::new();
                for pg in library.pages.values() {
                    let title_l = pg.document.title.to_lowercase();
                    let id_l = pg.document.key.id.to_lowercase();
                    let path_l = pg.path.to_string_lossy().to_lowercase();
                    let score = if title_l == needle || id_l == needle {
                        100
                    } else if title_l.starts_with(&needle) {
                        80
                    } else if title_l.contains(&needle) {
                        60
                    } else if pg
                        .document
                        .aliases
                        .iter()
                        .any(|a| a.to_lowercase().contains(&needle))
                    {
                        50
                    } else if id_l.contains(&needle) {
                        40
                    } else if pg
                        .document
                        .tags
                        .iter()
                        .any(|t| t.to_lowercase().contains(&needle))
                    {
                        35
                    } else if path_l.contains(&needle) {
                        20
                    } else {
                        continue;
                    };
                    scored.push((
                        score,
                        SwitcherRow {
                            target: SwitcherTarget::Doc(pg.document.key.id.clone()),
                            title: pg.document.title.clone(),
                            subtitle: strip_project_prefix(&pg.path)
                                .unwrap_or(&pg.path)
                                .display()
                                .to_string(),
                            badge: pg.document.origin.label().into(),
                        },
                    ));
                }
                scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
                rows = scored.into_iter().take(40).map(|(_, r)| r).collect();
            }
            rows.truncate(40);
            *rows_render.borrow_mut() = rows.iter().map(|r| r.target.clone()).collect();
            let cur_sel = if rows.is_empty() {
                0
            } else {
                sel_render.get().min(rows.len() - 1)
            };
            sel_render.set(cur_sel);
            let t = cx.theme();
            let mut list = v_flex()
                .id("doc-switcher-list")
                .w_full()
                .max_h(px(340.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .track_scroll(&scroll_render)
                .gap_0p5();
            if rows.is_empty() {
                list = list.child(
                    div()
                        .py_6()
                        .text_center()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("未找到匹配的文档、大纲或标签"),
                );
            } else {
                for (idx, row) in rows.into_iter().enumerate() {
                    let o_click = owner.clone();
                    let target = row.target.clone();
                    let is_active = idx == cur_sel;
                    list = list.child(
                        h_flex()
                            .id(("doc-sw-row", idx))
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(is_active, |s| s.bg(t.primary.opacity(0.14)))
                            .hover(|s| s.bg(t.muted))
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = o_click.update(cx, |v, cx| match &target {
                                    SwitcherTarget::Doc(id) => v.select_page(id, w, cx),
                                    SwitcherTarget::Heading(slug) => {
                                        let dark = cx.theme().is_dark();
                                        if let Some(d) = &mut v.desk {
                                            d.scroll_to_heading(slug, dark);
                                            cx.notify();
                                        }
                                    }
                                });
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded(px(3.))
                                    .bg(t.muted)
                                    .text_size(px(10.))
                                    .text_color(t.muted_foreground)
                                    .child(row.badge),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(row.title),
                            )
                            .child(
                                div()
                                    .max_w(px(200.))
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(t.muted_foreground)
                                    .child(row.subtitle),
                            ),
                    );
                }
            }
            let sel_key = sel_render.clone();
            let rows_key = rows_render.clone();
            let scroll_key = scroll_render.clone();
            dialog.w(px(580.)).title("快速切换文档").child(
                v_flex()
                    .gap_2()
                    .on_key_down(move |ev, w, cx| {
                        let len = rows_key.borrow().len();
                        if len == 0 {
                            return;
                        }
                        match ev.keystroke.key.as_str() {
                            "down" => {
                                let next = (sel_key.get() + 1) % len;
                                sel_key.set(next);
                                scroll_key.scroll_to_item(next);
                                cx.stop_propagation();
                                cx.refresh_windows();
                            }
                            "up" => {
                                let next = (sel_key.get() + len - 1) % len;
                                sel_key.set(next);
                                scroll_key.scroll_to_item(next);
                                cx.stop_propagation();
                                cx.refresh_windows();
                            }
                            "escape" => {
                                w.close_dialog(cx);
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    })
                    .child(
                        Input::new(&input)
                            .small()
                            .prefix(shell::icon("search"))
                            .cleanable(true),
                    )
                    .child(list),
            )
        });
        // 在 `open_dialog` 之后下一帧聚焦输入框，避免焦点被对话框外层吞掉或 Esc 失焦。
        w.on_next_frame(move |w, cx| {
            focus_after.read(cx).focus_handle(cx).focus(w, cx);
        });
    }
}
