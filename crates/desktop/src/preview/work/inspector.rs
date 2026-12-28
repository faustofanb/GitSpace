//! 平静的右侧常驻检视器：Handoff 摘录、工作树与 CI/CD 快照、会话文档与附件、默认折叠的元信息与双链。

use super::*;
use gpui_kit::component::tooltip::Tooltip;

impl WorkspacePreview {
    /// 渲染右侧可折检视器（`⌘⇧D`），默认保持低噪音。
    pub(super) fn work_inspector(&self, b: &Board, cx: &Context<Self>) -> Div {
        let mut inner = v_flex().w_full().min_w_0().p_2p5().gap_2p5();
        if let Some(page) = b.page() {
            let id = &page.document.key.id;
            let artifacts = b.cached_artifacts(id);
            let summary = b.summary(id);

            // 1. 滚动 Handoff 快照卡（使用紧凑 Markdown 渲染并约束折行防右侧裁切）
            let handoff_excerpt = b
                .cached_handoff(id)
                .filter(|raw| !raw.trim().is_empty())
                .and_then(|raw| {
                    let md_key = format!("work-handoff-{id}");
                    let compiled = b.compiled_markdown(&md_key, raw, cx.theme().is_dark());
                    crate::preview::documents::render_compact_markdown_excerpt(
                        &format!("insp-handoff-{id}"),
                        &compiled,
                        3,
                        cx,
                    )
                });
            let stale_opt = b.cached_handoff_staleness(id);
            let is_stale = stale_opt.is_some_and(|st| st.stale);
            let lines_text = if is_stale {
                "已过期".into()
            } else {
                artifacts
                    .filter(|a| a.has_handoff)
                    .map(|a| format!("{}/120 行", a.handoff_lines))
                    .unwrap_or_else(|| "未生成".into())
            };
            let h_card = v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .rounded(px(8.))
                .border_1()
                .border_color(if is_stale {
                    cx.theme().warning.opacity(0.6)
                } else {
                    crate::themes::elevated_border(cx)
                })
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.55))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Handoff 摘要"),
                        )
                        .child(shell::badge(
                            lines_text,
                            if is_stale {
                                shell::Tone::Warning
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                )
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p_2p5()
                        .gap_1p5()
                        .when(is_stale, |el| {
                            let first_reason = stale_opt
                                .and_then(|s| s.reasons.first().cloned())
                                .unwrap_or_else(|| "交接后工作树或需求发生变化".into());
                            el.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(cx.theme().warning)
                                    .whitespace_normal()
                                    .child(format!("⚠ {first_reason}")),
                            )
                        })
                        .child(if let Some(excerpt) = handoff_excerpt {
                            excerpt.into_any_element()
                        } else {
                            div()
                                .w_full()
                                .min_w_0()
                                .pr_1()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .whitespace_normal()
                                .child("暂无滚动摘要，可点击下方按钮编辑或由 MCP 压缩写入。")
                                .into_any_element()
                        })
                        .child(
                            Button::new("insp-open-handoff")
                                .xsmall()
                                .outline()
                                .label("查看 / 编辑 Handoff")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(b) = &mut v.board {
                                        b.active_tab = WorkTab::Spec;
                                        b.spec_doc_tab = SpecDocTab::Handoff;
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            inner = inner.child(h_card);

            // 2. 关联工作树与 CI/CD 快照
            if let Some(req) = b.data.worktree_reqs.get(id)
                && !req.worktrees.is_empty()
            {
                inner =
                    inner.child(self.render_linked_worktrees_sidebar(&req.worktrees, summary, cx));
            }
            if !b.template_worktrees().is_empty() {
                inner =
                    inner.child(self.render_template_worktrees_card(b.template_worktrees(), cx));
            }

            // 3. 默认折叠的元信息与双链
            let expanded = b.show_workspace_meta;
            let mut meta_box = v_flex()
                .w_full()
                .flex_shrink_0()
                .rounded(px(8.))
                .border_1()
                .border_color(crate::themes::elevated_border(cx))
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(
                    h_flex()
                        .id("work-meta-toggle")
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .child("元信息与双链"),
                        )
                        .child(
                            shell::icon(if expanded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            })
                            .size(px(12.)),
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(b) = &mut v.board {
                                b.show_workspace_meta = !b.show_workspace_meta;
                                cx.notify();
                            }
                        })),
                );
            if expanded {
                meta_box = meta_box
                    .child(shell::field(0, "需求 ID", page.document.key.id.clone(), cx))
                    .child(shell::field(
                        1,
                        "主记录",
                        page.path.display().to_string(),
                        cx,
                    ))
                    .child(shell::field(2, "Obsidian 双链", page.wiki(), cx))
                    .child(shell::field(
                        3,
                        "文档根",
                        b.data.vault.root().display().to_string(),
                        cx,
                    ));
                let lib = b.library();
                for (back, title) in [(false, "链接"), (true, "反链")] {
                    let links = lib.links(&page.document.key, back);
                    if links.is_empty() {
                        continue;
                    }
                    meta_box = meta_box.child(shell::section_header(title, Some(links.len()), cx));
                    for target_id in links {
                        let Some(target) = lib.pages.get(&target_id) else {
                            continue;
                        };
                        let from_id = page.document.key.id.clone();
                        let jump_id = target_id.clone();
                        let tip = format!("{} · {}", target.document.title, target.path.display());
                        meta_box = meta_box.child(
                            shell::row(
                                SharedString::from(format!(
                                    "work-rel-link-{}-{target_id}",
                                    if back { "in" } else { "out" }
                                )),
                                false,
                                false,
                                cx,
                            )
                            .flex_shrink_0()
                            .gap_1p5()
                            .child(shell::badge(
                                if target.document.kind == Kind::Requirement {
                                    "需求"
                                } else if target.document.kind == Kind::Knowledge {
                                    "知识"
                                } else {
                                    "项目"
                                },
                                shell::Tone::Neutral,
                                cx,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_xs()
                                    .child(target.document.title.clone()),
                            )
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .on_click(cx.listener(
                                move |v, _, w, cx| {
                                    v.jump_internal_target(
                                        &jump_id,
                                        None,
                                        Some(&from_id),
                                        true,
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        );
                    }
                }
            }
            inner = inner.child(meta_box);
        } else if !b.template_worktrees().is_empty() {
            inner = inner.child(self.render_template_worktrees_card(b.template_worktrees(), cx));
        }

        let scroll = div()
            .id("work-details")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(inner);
        shell::pane(cx)
            .child(shell::toolbar(cx).child(shell::title("检视器")))
            .child(scroll)
    }

    /// 渲染侧栏紧凑版「关联工作树」卡片（含实况闲置/脏数/CI 徽标）。
    fn render_linked_worktrees_sidebar(
        &self,
        links: &[WorktreeLink],
        summary: Option<&RequirementSummary>,
        cx: &Context<Self>,
    ) -> Div {
        let busy = self.busy();
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(crate::themes::elevated_border(cx))
            .bg(shell::elevated_bg(cx))
            .child(shell::section_header("关联工作树", Some(links.len()), cx));
        for (idx, wt) in links.iter().enumerate() {
            let wt_path_str = wt.path.display().to_string();
            let live = summary.and_then(|s| {
                s.worktrees
                    .iter()
                    .find(|w| w.path == wt_path_str)
                    .or_else(|| s.worktrees.iter().find(|w| w.repo == wt.repo))
            });
            let co_git = wt.checkout.clone();
            let repo_ops = wt.repo.clone();
            let path_ops = wt.path.clone();
            let path_term = wt.path.clone();
            let repo_term = wt.repo.clone();
            let br_term = wt.branch.clone();
            let br_tip = wt.branch.clone();
            card = card.child(
                v_flex()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_1p5()
                    .when(idx > 0, |r| {
                        r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(shell::badge(wt.repo.clone(), shell::Tone::Primary, cx))
                            .when(live.is_some_and(|w| w.is_idle_zero_diff), |r| {
                                r.child(shell::badge("闲置", shell::Tone::Warning, cx))
                            })
                            .child(
                                div()
                                    .id(("wt-side-br", idx))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .tooltip(move |w, cx| Tooltip::new(br_tip.clone()).build(w, cx))
                                    .child(wt.branch.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("wt-side-git", idx))
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("git-branch").size(px(12.)))
                                    .label("Git")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let q = v.query_for_checkout(co_git.clone());
                                        v.open_git(q, w, cx)
                                    })),
                            )
                            .child(
                                Button::new(("wt-side-ops", idx))
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("cpu").size(px(12.)))
                                    .label("运维")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_ops_for_checkout(
                                            repo_ops.clone(),
                                            path_ops.clone(),
                                            w,
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new(("wt-side-term", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("square-terminal").size(px(12.)))
                                    .label("终端")
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.open_path_in_external(
                                            path_term.clone(),
                                            &repo_term,
                                            Some(&br_term),
                                            None,
                                            true,
                                            cx,
                                        )
                                    })),
                            ),
                    ),
            );
        }
        card
    }

    /// 渲染本地模板开发环境工作树卡片。
    pub(super) fn render_template_worktrees_card(
        &self,
        links: &[WorktreeLink],
        cx: &Context<Self>,
    ) -> Div {
        let busy = self.busy();
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(crate::themes::elevated_border(cx))
            .bg(shell::elevated_bg(cx))
            .child(shell::section_header(
                "本地模板开发环境",
                Some(links.len()),
                cx,
            ));
        for (idx, wt) in links.iter().enumerate() {
            let co_git = wt.checkout.clone();
            let co_term = wt.checkout.clone();
            let repo_ops = wt.repo.clone();
            let path_ops = wt.path.clone();
            let path_term = wt.path.clone();
            let br_tip = wt.branch.clone();
            card = card.child(
                v_flex()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_1p5()
                    .when(idx > 0, |r| {
                        r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(shell::badge("模板", shell::Tone::Primary, cx))
                            .child(shell::badge(wt.repo.clone(), shell::Tone::Neutral, cx))
                            .child(
                                div()
                                    .id(("tpl-wt-br", idx))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .tooltip(move |w, cx| Tooltip::new(br_tip.clone()).build(w, cx))
                                    .child(wt.branch.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("tpl-wt-ops", idx))
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("play").size(px(12.)))
                                    .label("运维启动")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_ops_for_checkout(
                                            repo_ops.clone(),
                                            path_ops.clone(),
                                            w,
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new(("tpl-wt-term", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("square-terminal").size(px(12.)))
                                    .label("终端")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let id = v.start_terminal_session(
                                            co_term.clone(),
                                            path_term.clone(),
                                            w,
                                            cx,
                                        );
                                        v.focus_bg_run(id, w, cx);
                                    })),
                            )
                            .child(
                                Button::new(("tpl-wt-git", idx))
                                    .xsmall()
                                    .ghost()
                                    .disabled(busy)
                                    .icon(shell::icon("git-branch").size(px(12.)))
                                    .label("Git")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let q = v.query_for_checkout(co_git.clone());
                                        v.open_git(q, w, cx)
                                    })),
                            ),
                    ),
            );
        }
        card
    }
}
