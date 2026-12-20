//! 文档栏、正文和可停靠的本区关系。复用工作区的标题栏、列表行、空态与反馈。

use super::*;
use crate::preview::git::syntax::{Lang, highlight_line};
use gpui_kit::component::{
    clipboard::Clipboard,
    input::{Input, Textarea},
};

/// 轻量原生 Markdown 块级渲染：标题、引用、列表、分隔线及语法高亮代码块。
pub(in crate::preview) fn render_markdown_preview(text: &str, cx: &App) -> Div {
    let dark = cx.theme().is_dark();
    let mut out = v_flex().w_full().gap_1p5();
    let mut in_code = false;
    let mut code_lang = Lang::Plain;
    let mut code_buf: Vec<String> = vec![];
    let flush_code = |out: Div, lang: Lang, buf: &mut Vec<String>| -> Div {
        let mut blk = v_flex()
            .w_full()
            .p_2p5()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.45))
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .line_height(px(19.));
        for line in buf.drain(..) {
            if lang != Lang::Plain {
                let hl = highlight_line(lang, &line, dark);
                blk = blk.child(
                    div()
                        .whitespace_normal()
                        .child(StyledText::new(line).with_highlights(hl)),
                );
            } else {
                blk = blk.child(div().whitespace_normal().child(line));
            }
        }
        out.child(blk)
    };
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code {
                out = flush_code(out, code_lang, &mut code_buf);
                in_code = false;
                code_lang = Lang::Plain;
            } else {
                let tag = rest.trim().split_whitespace().next().unwrap_or("");
                code_lang = if tag.is_empty() {
                    Lang::Plain
                } else {
                    Lang::from_path(Path::new(&format!("f.{tag}")))
                };
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_buf.push(line.to_owned());
            continue;
        }
        if trimmed.is_empty() {
            out = out.child(div().h(px(6.)));
            continue;
        }
        if matches!(trimmed, "---" | "***" | "___") {
            out = out.child(
                div()
                    .w_full()
                    .h(px(1.))
                    .my_1()
                    .bg(cx.theme().border),
            );
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let content = trimmed[hashes + 1..].to_owned();
            let sz = match hashes {
                1 => 20.,
                2 => 17.,
                3 => 15.,
                _ => 14.,
            };
            out = out.child(
                div()
                    .mt_1p5()
                    .text_size(px(sz))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(content),
            );
            continue;
        }
        if let Some(quote) = trimmed.strip_prefix("> ") {
            out = out.child(
                div()
                    .pl_3()
                    .py_1()
                    .border_l_2()
                    .border_color(cx.theme().primary.opacity(0.6))
                    .bg(cx.theme().muted.opacity(0.28))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(quote.to_owned()),
            );
            continue;
        }
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            out = out.child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .pl_2()
                    .text_sm()
                    .line_height(px(21.))
                    .child(div().text_color(cx.theme().muted_foreground).child("•"))
                    .child(div().flex_1().min_w_0().whitespace_normal().child(item.to_owned())),
            );
            continue;
        }
        out = out.child(
            div()
                .text_sm()
                .line_height(px(22.))
                .whitespace_normal()
                .child(line.to_owned()),
        );
    }
    if in_code && !code_buf.is_empty() {
        out = flush_code(out, code_lang, &mut code_buf);
    }
    out
}

/// 同一文档类型在列表、编辑器和新建菜单使用相同的短名称。
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Requirement => "需求",
        Kind::Knowledge => "知识",
    }
}

impl WorkspacePreview {
    /// 跳转本区引用时解除不匹配的全文过滤，定位对应的虚拟列表行。
    fn select_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing() {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        if !desk.opened.shelf.library.pages.contains_key(id) {
            return;
        }
        if !desk.visible.iter().any(|s| s == id) {
            desk.search.update(cx, |s, cx| s.set_value("", window, cx));
            desk.filter(cx);
        }
        if let Some(pos) = desk.visible.iter().position(|s| s == id) {
            desk.selected = Some(id.to_owned());
            desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// 输入框有焦点时不接管方向键。
    pub(in crate::preview) fn navigate_documents(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &self.desk else { return };
        let pos = desk
            .visible
            .iter()
            .position(|s| Some(s) == desk.selected.as_ref())
            .unwrap_or(0);
        let next = match key {
            "up" => pos.saturating_sub(1),
            "down" => pos + 1,
            "enter" if desk.page().is_some() => return self.start_editor(None, window, cx),
            _ => return,
        };
        if let Some(id) = desk.visible.get(next).cloned() {
            self.select_page(&id, window, cx);
        }
    }

    /// 文档和知识共享一个新建入口，只建立 Markdown，不提前执行后续研发流程。
    fn new_menu(&self, desk: &Desk, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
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
                menu
            })
            .into_any_element()
    }

    /// 虚拟列表只构造屏幕可见项。错误路径与搜索结果分开，避免把故障展示为零篇。
    fn document_list(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let disabled = self.busy() || self.editing();
        let issues = &desk.opened.shelf.library.issues;
        let mut list = shell::pane(cx)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("文档  {}", desk.visible.len())))
                    .child(
                        shell::tool("refresh-documents", "refresh-cw", "核对本区文档   ⌘R")
                            .disabled(disabled)
                            .on_click(cx.listener(|view, _, window, cx| view.refresh(window, cx))),
                    )
                    .child(self.new_menu(desk, cx)),
            )
            .child(
                div().p_2().child(
                    Input::new(&desk.search)
                        .small()
                        .cleanable(true)
                        .disabled(self.editing())
                        .prefix(shell::icon("search")),
                ),
            );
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
        if desk.visible.is_empty() {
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
                    desk.visible.len(),
                    cx.processor(|view, range: std::ops::Range<usize>, window, cx| {
                        let Some(desk) = &view.desk else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|index| {
                                let id = desk.visible.get(index)?.clone();
                                let page = desk.opened.shelf.library.pages.get(&id)?;
                                let selected = desk.selected.as_ref() == Some(&id);
                                let focused = selected && view.focus.is_focused(window);
                                Some(
                                    shell::row(("document", index), selected, focused, cx)
                                        .child(shell::badge(
                                            label(page.document.kind),
                                            if page.document.kind == Kind::Requirement {
                                                shell::Tone::Primary
                                            } else {
                                                shell::Tone::Neutral
                                            },
                                            cx,
                                        ))
                                        .child(shell::text(
                                            ("doc-title", index),
                                            page.document.title.clone(),
                                        ))
                                        .when(view.editing(), |row| {
                                            row.opacity(0.6).cursor_default()
                                        })
                                        .when(!view.editing(), |row| {
                                            row.on_click(cx.listener(move |view, _, window, cx| {
                                                view.select_page(&id, window, cx)
                                            }))
                                        }),
                                )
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
        list.child(
            shell::footer_bar(cx)
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if desk.frozen.is_some() {
                            "快照已冻结"
                        } else if desk.opened.shelf.warning.is_some() || desk.fallback {
                            "原文查询"
                        } else {
                            "本区全文"
                        }),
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

    /// 普通编辑只涉及标题和 Markdown 正文，不开放状态或仓库绑定输入。
    fn editor_panel(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let new = editor.before.is_none();
        let verb = if new { "新建" } else { "编辑" };
        let busy = self.busy();
        shell::pane(cx)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("{verb}{}", label(editor.kind))))
                    .when(!new, |bar| {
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
            .when(editor.yaml, |panel| {
                panel.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(CodeEditor::new(&editor.raw).h(relative(1.)).disabled(busy)),
                )
            })
            .when(!editor.yaml, |panel| {
                panel.child(
                    v_flex()
                        .p_3()
                        .gap_2()
                        .flex_1()
                        .min_h_0()
                        .when(new, |form| {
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
                        .child(
                            h_flex()
                                .flex_1()
                                .min_h_0()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .child(
                                            Textarea::new(&editor.body)
                                                .h(relative(1.))
                                                .disabled(busy),
                                        ),
                                )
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

    /// 阅读原文时可检查完整属性头，正文不解释为可执行内容。
    fn reader_panel(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let panel = shell::pane(cx);
        let Some(page) = desk.page() else {
            return panel
                .child(shell::toolbar(cx).child(shell::title("Markdown")))
                .child(shell::empty(
                    "book-open",
                    "尚未选择文档",
                    "从左侧新建或选择本区需求与知识文档。",
                    cx,
                ));
        };
        let raw = page.raw.clone();
        let name = page.path.display().to_string();
        panel
            .child(
                shell::toolbar(cx)
                    .child(shell::title(page.document.title.clone()))
                    .child(
                        Button::new("original")
                            .small()
                            .ghost()
                            .label("含属性原文")
                            .on_click(move |_, window, cx| {
                                Self::show_raw(name.clone(), raw.clone(), window, cx)
                            }),
                    )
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
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.start_editor(None, window, cx)
                            })),
                    ),
            )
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
                    .child(
                        div()
                            .w_full()
                            .max_w(px(760.))
                            .child(render_markdown_preview(page.body(), cx)),
                    ),
            )
    }

    /// 详情按当前快照解析正向及反向引用。无对应本区 ID 的引用不能跳转。
    fn document_details(&self, desk: &Desk, cx: &Context<Self>) -> Div {
        let library = &desk.opened.shelf.library;
        let mut data = v_flex()
            .id("doc-details")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_2()
            .gap_1()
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
        if let Some(page) = desk
            .page()
            .filter(|_| desk.editor.as_ref().is_none_or(|e| e.before.is_some()))
        {
            let key = &page.document.key;
            data = data
                .child(shell::field(2, "文档 ID", key.id.clone(), cx))
                .child(shell::field(
                    3,
                    "相对路径",
                    page.path.display().to_string(),
                    cx,
                ))
                .child(shell::field(4, "Obsidian 双链", page.wiki(), cx));
            if let (Some(state), Some(round)) = (&page.document.state, page.document.round) {
                data = data.child(shell::field(
                    5,
                    "原文声明",
                    format!("{state} · 第 {round} 轮"),
                    cx,
                ));
            }
            for (back, title) in [(false, "链接"), (true, "反链")] {
                let links = library.links(key, back);
                data = data.child(shell::section_header(title, Some(links.len()), cx));
                for (index, id) in links.into_iter().enumerate() {
                    let Some(target) = library.pages.get(&id) else {
                        continue;
                    };
                    let row_id = if back { "backlink" } else { "outlink" };
                    let text_id = if back {
                        "backlink-text"
                    } else {
                        "outlink-text"
                    };
                    data = data.child(
                        shell::row((row_id, index), false, false, cx)
                            .flex_shrink_0()
                            .child(shell::text((text_id, index), target.document.title.clone()))
                            .when(self.editing(), |row| row.cursor_default())
                            .when(!self.editing(), |row| {
                                row.on_click(cx.listener(move |view, _, window, cx| {
                                    view.select_page(&id, window, cx)
                                }))
                            }),
                    );
                }
            }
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
        shell::panel(cx).flex_1().w_full().child(group).into_any_element()
    }

    /// 原文查看器和冲突查看器都提供逐版完整复制。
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
                            Clipboard::new("copy-original")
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
                                Clipboard::new(("conflict-copy", i))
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
