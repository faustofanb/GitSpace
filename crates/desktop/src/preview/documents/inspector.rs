//! 右侧 4 页签检查器（大纲 / 属性 / 关联与局部图谱 / 文档体检与预览修复）。

use super::*;
use gitspace_application::documents::{apply_quick_fix, update_document_properties};
use gitspace_domain::documents::{Document, FrontmatterPatch, QuickFixKind, preview_quick_fix};
use gpui_kit::component::{input::Input, tooltip::Tooltip};

/// 右侧文档检查器当前激活页签。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DocRightTab {
    #[default]
    Outline,
    Properties,
    Links,
    Health,
}

impl DocRightTab {
    /// 持久化字符串键。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Outline => "outline",
            Self::Properties => "properties",
            Self::Links => "links",
            Self::Health => "health",
        }
    }

    /// 从持久化配置恢复页签。
    pub(super) fn from_str(raw: &str) -> Self {
        match raw {
            "properties" => Self::Properties,
            "links" => Self::Links,
            "health" => Self::Health,
            _ => Self::Outline,
        }
    }
}

impl WorkspacePreview {
    /// 渲染右侧四页签检查器面板。
    pub(super) fn document_inspector(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let active_tab = desk.right_tab;
        let current = desk.page();
        let health_count = if desk.health_scope_all {
            desk.opened.shelf.library.health_report().total_issues()
        } else {
            current.map_or(0, |p| {
                desk.opened
                    .shelf
                    .library
                    .health_report()
                    .doc_issue_count(&p.document.key.id)
            })
        };

        let mut tabs_bar = h_flex()
            .w_full()
            .px_1p5()
            .py_1()
            .gap(px(2.))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .flex_shrink_0();
        for (tab, lbl) in [
            (DocRightTab::Outline, "大纲"),
            (DocRightTab::Properties, "属性"),
            (DocRightTab::Links, "关联"),
            (DocRightTab::Health, "体检"),
        ] {
            let on = active_tab == tab;
            let show_badge = tab == DocRightTab::Health && health_count > 0;
            let mut btn = Button::new(SharedString::from(format!("doc-rtab-{}", tab.as_str())))
                .xsmall()
                .flex_1()
                .label(if show_badge {
                    format!("{lbl} {health_count}")
                } else {
                    lbl.to_owned()
                });
            btn = if on { btn.primary() } else { btn.ghost() };
            tabs_bar = tabs_bar.child(btn.on_click(cx.listener(move |v, _, _, cx| {
                if let Some(d) = &mut v.desk {
                    d.right_tab = tab;
                    v.ui_state.doc_right_tab = tab.as_str().into();
                    v.persist_ui_state(cx);
                    cx.notify();
                }
            })));
        }

        let body = match active_tab {
            DocRightTab::Outline => self.inspector_outline(desk, cx),
            DocRightTab::Properties => self.inspector_properties(desk, cx),
            DocRightTab::Links => self.inspector_links(desk, cx),
            DocRightTab::Health => self.inspector_health(desk, cx),
        };

        shell::pane(cx).child(tabs_bar).child(body)
    }

    /// Tab 1：可点击标题大纲（联动阅读器 `scroll_to_heading` 与高亮）。
    fn inspector_outline(&self, desk: &Desk, cx: &Context<Self>) -> Stateful<Div> {
        let mut out = v_flex()
            .id("inspector-outline")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_2()
            .px_1p5()
            .gap(px(2.));
        let Some(page) = desk.page() else {
            return out.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未选择文档"),
            );
        };
        if page.document.outline.is_empty() {
            return out.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("当前文档暂无 Markdown 标题大纲"),
            );
        }
        let min_depth = page
            .document
            .outline
            .iter()
            .map(|h| h.depth)
            .min()
            .unwrap_or(1);
        for (idx, h) in page.document.outline.iter().enumerate() {
            let level = h.depth.saturating_sub(min_depth) as usize;
            let pad = px(6. + level.min(5) as f32 * 12.);
            let slug = h.slug.clone();
            let active = desk.highlight_slug.as_deref() == Some(slug.as_str());
            let tip = format!("L{} · {}", h.line, h.text);
            out = out.child(
                shell::row(("toc-item", idx), active, false, cx)
                    .flex_shrink_0()
                    .pl(pad)
                    .gap_1()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(9.5))
                            .text_color(cx.theme().muted_foreground.opacity(0.7))
                            .child(format!("H{}", h.depth)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .when(h.depth <= 2, |el| el.font_weight(FontWeight::MEDIUM))
                            .child(h.text.clone()),
                    )
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let dark = cx.theme().is_dark();
                        if let Some(d) = &mut v.desk {
                            d.scroll_to_heading(&slug, dark);
                            cx.notify();
                        }
                    })),
            );
        }
        out
    }

    /// Tab 2：结构化 Frontmatter 属性编辑（安全字段可写、受管字段锁定、文件信息可折叠）。
    fn inspector_properties(&self, desk: &Desk, cx: &Context<Self>) -> Stateful<Div> {
        let mut out = v_flex()
            .id("inspector-properties")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_2()
            .gap_1();
        let Some(page) = desk.page() else {
            return out.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未选择文档"),
            );
        };
        let writable =
            page.document.write_policy.is_writable() && page.document.format.is_markdown();
        let layout = desk.opened.vault.layout();
        let custom_props = Document::custom_properties_display(&page.raw, layout);

        let mut head = h_flex()
            .w_full()
            .px_2p5()
            .py_1()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("可编辑属性"),
            );
        if writable && !self.editing() && !self.busy() && desk.frozen.is_none() {
            let p_edit = page.clone();
            let v_edit = desk.opened.vault.clone();
            head = head.child(
                Button::new("prop-edit-btn")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("pencil").size(px(11.)))
                    .label("编辑属性")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_properties_editor_dialog(p_edit.clone(), v_edit.clone(), w, cx);
                    })),
            );
        } else {
            let reason = page.document.write_policy.reason_text();
            head = head.child(
                div()
                    .id("prop-ro-tip")
                    .text_size(px(10.))
                    .text_color(cx.theme().muted_foreground)
                    .tooltip(move |w, cx| Tooltip::new(reason).build(w, cx))
                    .child("只读"),
            );
        }
        out = out
            .child(head)
            .child(shell::field(0, "标题", page.document.title.clone(), cx))
            .child(shell::field(
                1,
                "标签",
                if page.document.tags.is_empty() {
                    "未设置".into()
                } else {
                    page.document.tags.join("、")
                },
                cx,
            ))
            .child(shell::field(
                2,
                "别名",
                if page.document.aliases.is_empty() {
                    "未设置".into()
                } else {
                    page.document.aliases.join("、")
                },
                cx,
            ));
        for (i, (k, v)) in custom_props.into_iter().enumerate() {
            out = out.child(shell::field(10 + i, &k, v, cx));
        }

        out = out
            .child(shell::section_header("受管与来源（锁定）", None, cx))
            .child(shell::field(
                100,
                "文档 ID",
                page.document.key.id.clone(),
                cx,
            ))
            .child(shell::field(
                101,
                "来源域",
                page.document.origin.label().into(),
                cx,
            ))
            .child(shell::field(
                102,
                "写权限",
                page.document.write_policy.reason_text().into(),
                cx,
            ));
        if let (Some(state), Some(round)) = (&page.document.state, page.document.round) {
            out = out.child(shell::field(
                103,
                "声明状态",
                format!("{state} · 第 {round} 轮"),
                cx,
            ));
        }
        if let Some(acc) = &page.document.acceptance {
            out = out.child(shell::field(104, "验收标记", acc.clone(), cx));
        }

        let wiki = page.wiki();
        let disk_display = desk
            .selected_disk_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "加载中…".into());
        out = out
            .child(shell::section_header("文件信息", None, cx))
            .child(shell::field(
                200,
                "相对路径",
                strip_project_prefix(&page.path)
                    .unwrap_or(&page.path)
                    .display()
                    .to_string(),
                cx,
            ))
            .child(shell::field(201, "实际路径", disk_display, cx))
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(wiki.clone()),
                    )
                    .child(
                        shell::CopyButton::new("copy-doc-wikilink")
                            .value(SharedString::from(wiki))
                            .tooltip("复制 Obsidian 双链"),
                    ),
            );
        out
    }

    /// Tab 3：局部关联图谱 + 所属需求 + 出链 + 带行号上下文的反链列表。
    fn inspector_links(&self, desk: &Desk, cx: &Context<Self>) -> Stateful<Div> {
        let library = &desk.opened.shelf.library;
        let mut out = v_flex()
            .id("inspector-links")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_2()
            .gap_1();
        let Some(page) = desk.page() else {
            return out.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未选择文档"),
            );
        };
        let key = &page.document.key;
        let graph = library.local_graph(&key.id, desk.graph_hops);
        out = out.child(graph::render_local_graph(&graph, desk.graph_hops, cx));

        if let Some(req_id) = page.document.owner_requirement.clone() {
            let owner_title = library
                .pages
                .get(&req_id)
                .map(|p| format!("{req_id} · {}", p.document.title))
                .unwrap_or_else(|| req_id.clone());
            out = out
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
                    .on_click(cx.listener(move |v, _, w, cx| v.select_page(&req_id, w, cx))),
                );
        }

        let outgoing = library.links(key, false);
        out = out.child(shell::section_header("正向出链", Some(outgoing.len()), cx));
        for id in outgoing {
            let Some(target) = library.pages.get(&id) else {
                continue;
            };
            let title = target.document.title.clone();
            out = out.child(
                shell::row(
                    SharedString::from(format!("ins-out-{}-{id}", key.id)),
                    false,
                    false,
                    cx,
                )
                .flex_shrink_0()
                .gap_1p5()
                .child(
                    shell::icon("arrow-up-right")
                        .size(px(12.))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(div().min_w_0().flex_1().truncate().text_xs().child(title))
                .on_click(cx.listener(move |v, _, w, cx| v.select_page(&id, w, cx))),
            );
        }

        let mentions = library.backlink_mentions(key);
        out = out.child(shell::section_header(
            "反向引用语境",
            Some(mentions.len()),
            cx,
        ));
        for (i, m) in mentions.iter().enumerate() {
            let from_id = m.from.clone();
            let jump_line = m.line;
            let src_title = library
                .pages
                .get(&from_id)
                .map(|p| p.document.title.clone())
                .unwrap_or_else(|| from_id.clone());
            let loc = match (m.line, m.anchor.as_deref()) {
                (Some(l), Some(a)) if !a.trim().is_empty() => format!("L{l} · #{a}"),
                (Some(l), _) => format!("L{l}"),
                (None, Some(a)) if !a.trim().is_empty() => format!("YAML · #{a}"),
                (None, _) => "YAML".into(),
            };
            let excerpt = m.context.clone();
            out = out.child(
                v_flex()
                    .id(("ins-bl", i))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_0p5()
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().muted.opacity(0.6)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.select_page(&from_id, w, cx);
                        if let Some(line) = jump_line {
                            let dark = cx.theme().is_dark();
                            if let Some(d) = &mut v.desk
                                && let Some(src_page) = d.page().cloned()
                                && src_page.document.format.is_markdown()
                            {
                                let compiled = d.compiled_for_page(&src_page, dark);
                                if let Some(idx) = compiled.block_for_line(line) {
                                    d.body_scroll.scroll_to_top_of_item(idx);
                                    cx.notify();
                                }
                            }
                        }
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(
                                shell::icon("corner-down-right")
                                    .size(px(11.))
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(src_title),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(loc),
                            ),
                    )
                    .when(!excerpt.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(cx.theme().muted_foreground)
                                .whitespace_normal()
                                .child(excerpt),
                        )
                    }),
            );
        }
        out
    }

    /// Tab 4：文档健康体检（当前文档 / 全库切换）、预览后应用一键修复与创建断链目标。
    fn inspector_health(&self, desk: &Desk, cx: &Context<Self>) -> Stateful<Div> {
        let library = &desk.opened.shelf.library;
        let report = library.health_report();
        let all_scope = desk.health_scope_all;
        let t = cx.theme();
        let mut out = v_flex()
            .id("inspector-health")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_2()
            .gap_1p5();

        out = out.child(
            h_flex()
                .w_full()
                .px_2p5()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("health-scope-doc")
                                .xsmall()
                                .label("当前文档")
                                .when(!all_scope, |b| b.primary())
                                .when(all_scope, |b| b.ghost())
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(d) = &mut v.desk {
                                        d.health_scope_all = false;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("health-scope-all")
                                .xsmall()
                                .label(format!("全库 {}", report.total_issues()))
                                .when(all_scope, |b| b.primary())
                                .when(!all_scope, |b| b.ghost())
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(d) = &mut v.desk {
                                        d.health_scope_all = true;
                                        cx.notify();
                                    }
                                })),
                        ),
                ),
        );

        let target_ids: Vec<String> = if all_scope {
            library.pages.keys().cloned().collect()
        } else if let Some(p) = desk.page() {
            vec![p.document.key.id.clone()]
        } else {
            Vec::new()
        };

        let mut shown_any = false;
        let mut card_seq = 0usize;
        if all_scope && !report.parse_issues.is_empty() {
            shown_any = true;
            out = out.child(shell::section_header(
                "解析与身份异常",
                Some(report.parse_issues.len()),
                cx,
            ));
            for (path, err_msg) in report.parse_issues.iter().take(40) {
                out = out.child(
                    v_flex()
                        .mx_2()
                        .p_2()
                        .gap_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.danger.opacity(0.35))
                        .bg(t.danger.opacity(0.05))
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(shell::icon("circle-x").size(px(11.)).text_color(t.danger))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(path.display().to_string()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .whitespace_normal()
                                .text_color(t.muted_foreground)
                                .child(err_msg.clone()),
                        ),
                );
            }
        }
        for doc_id in &target_ids {
            let Some(page) = library.pages.get(doc_id) else {
                continue;
            };
            if let Some(warns) = report.warnings.get(doc_id) {
                for warn in warns {
                    shown_any = true;
                    card_seq += 1;
                    let fix_opt = warn.fixes.first().cloned();
                    let p_fix = page.clone();
                    let v_fix = desk.opened.vault.clone();
                    let did = doc_id.clone();
                    let msg = warn.message.clone();
                    out = out.child(
                        v_flex()
                            .mx_2()
                            .p_2()
                            .gap_1()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.warning.opacity(0.35))
                            .bg(t.warning.opacity(0.06))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        shell::icon("alert-triangle")
                                            .size(px(11.))
                                            .text_color(t.warning),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(if all_scope {
                                                page.document.title.clone()
                                            } else {
                                                warn.line
                                                    .map(|l| format!("第 {l} 行"))
                                                    .unwrap_or_else(|| "规范提示".into())
                                            }),
                                    ),
                            )
                            .child(div().text_xs().whitespace_normal().child(msg))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when(all_scope, |bar| {
                                        bar.child(
                                            Button::new(("hl-open", card_seq))
                                                .xsmall()
                                                .ghost()
                                                .label("定位")
                                                .on_click(cx.listener(move |v, _, w, cx| {
                                                    v.select_page(&did, w, cx);
                                                })),
                                        )
                                    })
                                    .when_some(
                                        fix_opt.filter(|_| {
                                            page.document.write_policy.is_writable()
                                                && !self.editing()
                                                && !self.busy()
                                                && desk.frozen.is_none()
                                        }),
                                        |bar, fix| {
                                            bar.child(
                                                Button::new(("hl-fix", card_seq))
                                                    .xsmall()
                                                    .outline()
                                                    .label("预览修复")
                                                    .on_click(cx.listener(move |v, _, w, cx| {
                                                        v.open_quick_fix_preview(
                                                            p_fix.clone(),
                                                            v_fix.clone(),
                                                            fix.clone(),
                                                            w,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        },
                                    ),
                            ),
                    );
                }
            }

            if let Some(broken) = report.broken_links.get(doc_id) {
                for brk in broken {
                    shown_any = true;
                    card_seq += 1;
                    let target_name = brk.target.clone();
                    let target_create = brk.target.clone();
                    let cand_opt = brk.candidates.first().cloned().or_else(|| {
                        desk.broken_link_candidates
                            .get(&brk.target)
                            .and_then(|c| c.clone())
                    });
                    let p_fix = page.clone();
                    let v_fix = desk.opened.vault.clone();
                    let old_t = brk.target.clone();
                    let brk_doc_id = doc_id.clone();
                    let brk_header = if all_scope {
                        match brk.line {
                            Some(l) => format!("{} · 第 {l} 行", page.document.title),
                            None => page.document.title.clone(),
                        }
                    } else {
                        match brk.line {
                            Some(l) => format!("第 {l} 行 · 断链：[[{target_name}]]"),
                            None => format!("断链：[[{target_name}]]"),
                        }
                    };
                    out = out.child(
                        v_flex()
                            .mx_2()
                            .p_2()
                            .gap_1()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.warning.opacity(0.35))
                            .bg(t.warning.opacity(0.05))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        shell::icon("unlink").size(px(11.)).text_color(t.warning),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .child(brk_header),
                                    ),
                            )
                            .when(all_scope, |card| {
                                card.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(t.muted_foreground)
                                        .truncate()
                                        .child(format!("未解析引用：[[{target_name}]]")),
                                )
                            })
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .when(all_scope, |bar| {
                                        bar.child(
                                            Button::new(("brk-open", card_seq))
                                                .xsmall()
                                                .ghost()
                                                .label("定位")
                                                .on_click(cx.listener(move |v, _, w, cx| {
                                                    v.select_page(&brk_doc_id, w, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new(("brk-create", card_seq))
                                            .xsmall()
                                            .outline()
                                            .label("创建目标")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                v.start_new_knowledge_prefilled(
                                                    target_create.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .when_some(
                                        cand_opt.filter(|_| {
                                            page.document.write_policy.is_writable()
                                                && !self.editing()
                                                && !self.busy()
                                                && desk.frozen.is_none()
                                        }),
                                        |bar, cand| {
                                            let fix = QuickFixKind::ReplaceWikiTarget {
                                                from: old_t.clone(),
                                                to: cand.clone(),
                                            };
                                            bar.child(
                                                Button::new(("brk-fix", card_seq))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(format!("改为 {cand}"))
                                                    .on_click(cx.listener(move |v, _, w, cx| {
                                                        v.open_quick_fix_preview(
                                                            p_fix.clone(),
                                                            v_fix.clone(),
                                                            fix.clone(),
                                                            w,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        },
                                    ),
                            ),
                    );
                }
            }
        }

        if all_scope && !report.orphans.is_empty() {
            shown_any = true;
            out = out.child(shell::section_header(
                "孤立知识文档",
                Some(report.orphans.len()),
                cx,
            ));
            for (i, oid) in report.orphans.iter().take(20).enumerate() {
                let title = library
                    .pages
                    .get(oid)
                    .map(|p| p.document.title.clone())
                    .unwrap_or_else(|| oid.clone());
                let jump = oid.clone();
                out = out.child(
                    shell::row(("orphan", i), false, false, cx)
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            shell::icon("circle-dashed")
                                .size(px(11.))
                                .text_color(t.muted_foreground),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(title))
                        .on_click(cx.listener(move |v, _, w, cx| v.select_page(&jump, w, cx))),
                );
            }
        }

        let skipped_large = desk.opened.shelf.skipped_large;
        let skipped_count = desk.opened.shelf.skipped_count;
        let truncated = desk.opened.shelf.truncated;
        let skipped_sym = desk.opened.shelf.skipped_symlinks.len();
        if skipped_large > 0 || skipped_count > 0 || truncated || skipped_sym > 0 {
            out = out.child(shell::section_header("扫描跳过摘要", None, cx));
            if truncated {
                out = out.child(
                    div()
                        .px_2p5()
                        .text_xs()
                        .text_color(t.warning)
                        .child("已触发单次扫描上限，建议在设置中排除产物目录"),
                );
            }
            if skipped_count > 0 {
                out = out.child(
                    div()
                        .px_2p5()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child(format!("跳过文件总数：{skipped_count} 个")),
                );
            }
            if skipped_large > 0 {
                out = out.child(
                    div()
                        .px_2p5()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child(format!("超大或二进制文件：{skipped_large} 个")),
                );
            }
            if skipped_sym > 0 {
                out = out.child(
                    div()
                        .px_2p5()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child(format!("孤立符号链接：{skipped_sym} 个（已安全跳过）")),
                );
            }
        }

        if !shown_any {
            out = out.child(
                div()
                    .p_4()
                    .text_center()
                    .text_xs()
                    .text_color(t.success)
                    .child("未发现断链或规范告警"),
            );
        }
        out
    }

    /// 打开结构化安全属性编辑弹窗（标题、标签、别名及单个自定义顶层键）。
    fn open_properties_editor_dialog(
        &self,
        page: Arc<Page>,
        vault: LocalVault,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("文档标题")
                .default_value(page.document.title.clone())
        });
        let tags_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("逗号分隔，如：架构, 索引")
                .default_value(page.document.tags.join(", "))
        });
        let aliases_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("逗号分隔，用于双链别名匹配")
                .default_value(page.document.aliases.join(", "))
        });
        let custom_k = cx.new(|cx| InputState::new(w, cx).placeholder("可选自定义键（如 owner）"));
        let custom_v = cx.new(|cx| {
            InputState::new(w, cx).placeholder("值（支持标量或 [a, b]；留空则删除该键）")
        });
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let (ti, tg, al, ck, cv) = (
                title_in.clone(),
                tags_in.clone(),
                aliases_in.clone(),
                custom_k.clone(),
                custom_v.clone(),
            );
            let (owner, page_save, vault_save) = (owner.clone(), page.clone(), vault.clone());
            dialog
                .w(px(520.))
                .title(format!("编辑文档属性 · {}", page.document.key.id))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("仅修改安全字段与自定义属性，受管字段与正文保持原样。"),
                        )
                        .child(div().text_xs().child("标题"))
                        .child(Input::new(&title_in).small())
                        .child(div().text_xs().child("业务标签"))
                        .child(Input::new(&tags_in).small())
                        .child(div().text_xs().child("别名（aliases）"))
                        .child(Input::new(&aliases_in).small())
                        .child(div().text_xs().child("新增/修改/移除自定义属性"))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().w(px(160.)).child(Input::new(&custom_k).small()))
                                .child(div().flex_1().child(Input::new(&custom_v).small())),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("prop-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("prop-save")
                                .small()
                                .primary()
                                .label("保存属性")
                                .on_click(move |_, w, cx| {
                                    let next_title = ti.read(cx).value().trim().to_owned();
                                    let next_tags = gitspace_domain::documents::normalize_tags(
                                        tg.read(cx)
                                            .value()
                                            .split([',', '，', ';', '；'])
                                            .map(str::to_owned),
                                    );
                                    let next_aliases: Vec<String> = al
                                        .read(cx)
                                        .value()
                                        .split([',', '，', ';', '；'])
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    let key_txt = ck.read(cx).value().trim().to_owned();
                                    let val_txt = cv.read(cx).value().trim().to_owned();
                                    let mut patch = FrontmatterPatch {
                                        title: (!next_title.is_empty()
                                            && next_title != page_save.document.title)
                                            .then_some(next_title),
                                        tags: (next_tags != page_save.document.tags)
                                            .then_some(next_tags),
                                        aliases: (next_aliases != page_save.document.aliases)
                                            .then_some(next_aliases),
                                        ..FrontmatterPatch::default()
                                    };
                                    if !key_txt.is_empty() {
                                        if val_txt.is_empty() {
                                            patch.remove_custom.push(key_txt);
                                        } else {
                                            patch.set_custom_text(key_txt, &val_txt);
                                        }
                                    }
                                    w.close_dialog(cx);
                                    let v_bg = vault_save.clone();
                                    let p_bg = page_save.clone();
                                    let doc_id = page_save.document.key.id.clone();
                                    let _ = owner.update(cx, |v, cx| {
                                        v.run("更新文档属性", None, w, cx, move |_| {
                                            match update_document_properties(&v_bg, p_bg, &patch) {
                                                Ok(_) => {
                                                    let current = v_bg
                                                        .refresh(None, false)
                                                        .map(Arc::new)
                                                        .map_err(|e| {
                                                            io::Error::other(format!(
                                                                "属性已更新，刷新失败 · {e}"
                                                            ))
                                                        });
                                                    Ok(Response::Updated(current, Some(doc_id))
                                                        .outcome())
                                                }
                                                Err(SaveError::Conflict(_)) => {
                                                    Err(io::Error::other(
                                                        "文档在外部已修改，请刷新后重试",
                                                    ))
                                                }
                                                Err(SaveError::Refused(e)) => {
                                                    Err(io::Error::other(format!(
                                                        "更新属性被拒绝 · {e}"
                                                    )))
                                                }
                                            }
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 预览修复前后差异并确认后经 CAS 写回单篇文档。
    fn open_quick_fix_preview(
        &self,
        page: Arc<Page>,
        vault: LocalVault,
        fix: QuickFixKind,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview_next = preview_quick_fix(&page.raw, vault.layout(), &page.document.title, &fix);
        let next_text = match preview_next {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("无法生成修复预览 · {e}");
                w.open_alert_dialog(cx, move |d, _, _| {
                    d.title("修复预览失败").description(msg.clone())
                });
                return;
            }
        };
        let before_lines: Vec<&str> = page.raw.lines().collect();
        let after_lines: Vec<&str> = next_text.lines().collect();
        let first_diff = before_lines
            .iter()
            .zip(after_lines.iter())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| before_lines.len().min(after_lines.len()));
        let win_start = first_diff.saturating_sub(8);
        let b_end = (win_start + 24).min(before_lines.len());
        let a_end = (win_start + 24).min(after_lines.len());
        let before_snip = before_lines.get(win_start..b_end).unwrap_or(&[]).join("\n");
        let after_snip = after_lines.get(win_start..a_end).unwrap_or(&[]).join("\n");
        let before_label = format!(
            "修复前（第 {}–{} 行）",
            win_start + 1,
            b_end.max(win_start + 1)
        );
        let after_label = format!(
            "修复后（第 {}–{} 行）",
            win_start + 1,
            a_end.max(win_start + 1)
        );
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let (o_apply, p_apply, v_apply, f_apply) =
                (owner.clone(), page.clone(), vault.clone(), fix.clone());
            dialog
                .width(px(720.))
                .title(format!("预览一键修复 · {}", page.document.title))
                .description("确认后通过 CAS 条件写回原文；若外部已修改则拒绝覆盖。")
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_stretch()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .max_h(px(300.))
                                .p_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(t.border)
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(t.muted_foreground)
                                        .child(before_label.clone()),
                                )
                                .child(
                                    div()
                                        .id("qf-before")
                                        .w_full()
                                        .min_w_0()
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .overflow_x_hidden()
                                        .whitespace_normal()
                                        .text_xs()
                                        .font_family(t.mono_font_family.clone())
                                        .child(before_snip.clone()),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .max_h(px(300.))
                                .p_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(t.primary.opacity(0.45))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(t.primary)
                                        .child(after_label.clone()),
                                )
                                .child(
                                    div()
                                        .id("qf-after")
                                        .w_full()
                                        .min_w_0()
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .overflow_x_hidden()
                                        .whitespace_normal()
                                        .text_xs()
                                        .font_family(t.mono_font_family.clone())
                                        .child(after_snip.clone()),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("qf-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("qf-confirm")
                                .small()
                                .primary()
                                .label("应用修复")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let v_bg = v_apply.clone();
                                    let p_bg = p_apply.clone();
                                    let f_bg = f_apply.clone();
                                    let doc_id = p_apply.document.key.id.clone();
                                    let _ = o_apply.update(cx, |v, cx| {
                                        v.run("应用文档修复", None, w, cx, move |_| {
                                            match apply_quick_fix(&v_bg, p_bg, &f_bg) {
                                                Ok(_) => {
                                                    let current = v_bg
                                                        .refresh(None, false)
                                                        .map(Arc::new)
                                                        .map_err(|e| {
                                                            io::Error::other(format!(
                                                                "修复已写回，刷新失败 · {e}"
                                                            ))
                                                        });
                                                    Ok(Response::Updated(current, Some(doc_id))
                                                        .outcome())
                                                }
                                                Err(SaveError::Conflict(_)) => {
                                                    Err(io::Error::other(
                                                        "文档在外部已修改，已取消修复",
                                                    ))
                                                }
                                                Err(SaveError::Refused(e)) => Err(
                                                    io::Error::other(format!("修复被拒绝 · {e}")),
                                                ),
                                            }
                                        });
                                    });
                                }),
                        ),
                )
        });
    }
}
