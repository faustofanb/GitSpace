//! 需求页的同区关系和已完成轮次。关联只修改当前来源，重开必须再次确认。
use super::*;
use gitspace_application::rounds::{self, Reopen};
use gitspace_domain::documents::{Frozen, Relation};
use gpui_kit::component::input::Input;

impl WorkspacePreview {
    /// 每次尝试重开都核对所有必选仓，准备中的新树不代表旧轮已经变更。
    pub(super) fn plan_round(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.board.as_ref().and_then(Board::page).cloned() else {
            return;
        };
        let catalog = self.session.catalog.clone();
        self.run("核对各仓保留点", None, w, cx, move |db| {
            let plan = rounds::prepare(&LocalWorkspace::new(db, catalog), page)?;
            Ok(Response::Reopen(Box::new(plan)).outcome())
        })
    }

    /// 所有起点、测试来源和独立确认动作集中在最后一步。
    pub(super) fn confirm_round(&self, plan: Reopen, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let old = plan.prior();
        let title = format!(
            "{} · 重开为第 {} 轮",
            plan.page().document.key.id,
            old.round + 1
        );
        let rows: Vec<(String, String, String)> = old
            .origins
            .iter()
            .map(|(repo, o)| {
                (
                    repo.clone(),
                    format!("{} → {}", o.tip.short(), o.next.short()),
                    format!("可追溯测试 {} / {}", o.carried.len(), o.tests.len()),
                )
            })
            .collect();
        w.open_alert_dialog(cx, move |d, _, cx| {
            let owner = owner.clone();
            let plan = plan.clone();
            let save = Button::new("confirm-reopen")
                .small()
                .primary()
                .label("确认重开")
                .on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    let _ = owner.update(cx, |v, cx| {
                        if v.ticket != ticket || v.busy() {
                            return;
                        }
                        let Some(b) = &v.board else { return };
                        let mut book = b.data.book.clone();
                        let vault = b.data.vault.clone();
                        let plan = plan.clone();
                        let catalog = v.session.catalog.clone();
                        v.run("冻结原件并启用新轮", None, w, cx, move |db| {
                            let after = LocalWorkspace::new(db, catalog).reopen(&plan)?;
                            let id = after.document.key.id.clone();
                            book.selected = Some(Focus::Page(
                                id.clone(),
                                after.document.round.unwrap_or_default(),
                            ));
                            let warning = vault.save_notebook(book).err().map(|e| e.to_string());
                            Ok(Response::Published(id, warning).outcome())
                        })
                    });
                });
            let mut list = v_flex().w_full().gap_1();
            for (idx, (repo, range, tests)) in rows.iter().enumerate() {
                list = list.child(
                    h_flex()
                        .id(("round-base-row", idx))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.45))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(repo.clone()),
                        )
                        .child(shell::badge(range.clone(), shell::Tone::Neutral, cx))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tests.clone()),
                        ),
                );
            }
            d.width(px(640.))
                .title(title.clone())
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_scroll_card(
                            "round-bases",
                            px(260.),
                            list,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "保留上轮原文、测试与保留分支。新轮重新核验，只交付从新起点产生的改动。",
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .footer(DialogFooter::new().child(back()).child(save))
        });
    }

    /// 通过经核对的历史引用回读，不把历史当成当前可编辑需求。
    pub(super) fn open_prior(&mut self, record: Frozen, w: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let Some(page) = b.page().cloned() else {
            return;
        };
        let vault = b.data.vault.clone();
        self.run("核对历史原文", None, w, cx, move |_| {
            Ok(Response::Prior(vault.archived(&page, &record)?).outcome())
        })
    }

    /// 从历史原文展示上轮证据，不向当前轮写回状态。
    pub(super) fn prior_detail(&self, page: &Page, w: &mut Window, cx: &mut Context<Self>) {
        let title = format!(
            "{} · 第 {} 轮 · 冻结原文",
            page.document.key.id,
            page.document.round.unwrap_or_default()
        );
        let mut details = vec![page.body().into()];
        if let Some(flow) = page
            .document
            .project
            .as_ref()
            .and_then(|p| p.delivery.as_ref())
        {
            for (repo, l) in &flow.repos {
                details.push(repo.clone());
                if let Some(done) = &l.finish {
                    details.push(format!(
                        "{} · {} · {}",
                        done.branch,
                        done.head.as_str(),
                        done.reason
                    ))
                }
                for e in &l.evidence {
                    details.push(format!("{} · {} · {}", e.kind.label(), e.detail, e.input))
                }
                for s in &l.sources {
                    details.push(format!(
                        "{} · {} · {}",
                        s.track.label(),
                        s.oid.as_str(),
                        s.reason
                    ))
                }
                for (name, t) in &l.targets {
                    for m in &t.results {
                        details.push(format!(
                            "{name} · {} → {} · {}",
                            m.source.short(),
                            m.checked.short(),
                            m.reason
                        ))
                    }
                }
            }
            details.extend(flow.log.iter().cloned())
        }
        let text = details.join("\n");
        w.open_alert_dialog(cx, move |d, _, cx| {
            d.width(px(680.))
                .title(title.clone())
                .child(shell::dialog_scroll_card(
                    "previous",
                    px(420.),
                    v_flex().w_full().child(
                        div()
                            .w_full()
                            .text_xs()
                            .line_height(px(18.))
                            .font_family(cx.theme().mono_font_family.clone())
                            .whitespace_normal()
                            .child(text.clone()),
                    ),
                    cx,
                ))
                .footer(DialogFooter::new().child(back()))
        });
    }

    /// 已有关系按正向和反向显示。切换目标仍使用原来的需求选择和偏好持久化入口。
    pub(super) fn relations(&self, b: &Board, page: &Page, cx: &Context<Self>) -> Div {
        let library = &b.data.shelf.library;
        let active = &page.document.key.id;
        let mut body = v_flex().gap_1();
        if page.document.state.as_deref() != Some("done")
            && library
                .pages
                .values()
                .any(|p| p.document.kind == Kind::Requirement && &p.document.key.id != active)
        {
            body = body.child(
                Button::new("relate")
                    .small()
                    .outline()
                    .label("关联本区需求")
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| v.link_dialog(w, cx))),
            );
        }
        for (i, edge) in library.edges.iter().enumerate() {
            let (target, reverse) = if &edge.from == active {
                (&edge.to, false)
            } else if &edge.to == active {
                (&edge.from, true)
            } else {
                continue;
            };
            let Some(p) = library
                .pages
                .get(target)
                .filter(|p| p.document.kind == Kind::Requirement)
            else {
                continue;
            };
            let label = match (edge.kind, reverse) {
                (Relation::Requires, false) => "前置需求",
                (Relation::Requires, true) => "后续需求",
                (Relation::Reopens, false) => "重开自",
                (Relation::Reopens, true) => "由此重开",
                (Relation::Related, _) => "关联",
                _ => continue,
            };
            let key = Focus::Page(target.clone(), p.document.round.unwrap_or_default());
            body = body.child(
                shell::row(("work-link", i), false, false, cx)
                    .child(shell::text(
                        ("work-target", i),
                        format!("{label} · {target} · {}", p.document.title),
                    ))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(b) = &mut v.board {
                            b.filter = Filter::All;
                            b.search.update(cx, |s, cx| s.set_value("", w, cx));
                        }
                        v.pick_work(ItemFocus::Saved(key.clone()), w, cx)
                    })),
            );
        }
        body
    }

    /// 显式显示来源和候选，选择关系即确认只在当前主记录追加。环和重复由库与用例拒绝。
    fn link_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let Some(page) = b.page().cloned() else {
            return;
        };
        let library = b.data.shelf.clone();
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_alert_dialog(cx, move |d, _, cx| {
            let mut list = v_flex().w_full().gap_1();
            let mut shown = 0usize;
            for (i, other) in library.library.pages.values().enumerate() {
                if other.document.kind != Kind::Requirement
                    || other.document.key == page.document.key
                {
                    continue;
                }
                let mut row = h_flex()
                    .id(("relation-row", i))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .when(shown > 0, |r| {
                        r.border_t_1().border_color(cx.theme().border.opacity(0.45))
                    })
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(format!(
                        "{} · {}",
                        other.document.key.id, other.document.title
                    )));
                shown += 1;
                for (j, (label, kind)) in [
                    ("关联", Relation::Related),
                    ("设为前置", Relation::Requires),
                    ("重开自", Relation::Reopens),
                ]
                .into_iter()
                .enumerate()
                {
                    let view = owner.clone();
                    let page = page.clone();
                    let target = other.clone();
                    row = row.child(
                        Button::new(("relation", i * 3 + j))
                            .xsmall()
                            .outline()
                            .label(label)
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = view.update(cx, |v, cx| {
                                    if v.ticket != ticket || v.busy() {
                                        return;
                                    }
                                    let Some(b) = &v.board else { return };
                                    let vault = b.data.vault.clone();
                                    let page = page.clone();
                                    let target = target.clone();
                                    v.run("核对并保存同区关系", None, w, cx, move |_| {
                                        let latest = vault.refresh(None, false)?;
                                        rounds::relate(
                                            &vault,
                                            &latest.library,
                                            page,
                                            &target,
                                            kind,
                                        )
                                        .map_err(|e| {
                                            match e {
                                                SaveError::Refused(e) => e,
                                                SaveError::Conflict(_) => {
                                                    io::Error::other("关系原文已变化，请重读")
                                                }
                                            }
                                        })?;
                                        load(vault, false)
                                    });
                                });
                            }),
                    );
                }
                list = list.child(row);
            }
            d.width(px(660.))
                .title(format!("{} · 添加关系", page.document.key.id))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_scroll_card(
                            "relation-choices",
                            px(320.),
                            list,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "点击右侧关系即写入本需求。对方状态和轮次保持不变。",
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .footer(DialogFooter::new().child(back()))
        });
    }

    /// 弹出业务标签编辑对话框（支持逗号分隔输入、点击既有标签快捷切换与清空，直接写回 Markdown Frontmatter）。
    pub(super) fn edit_requirement_tags_dialog(
        &self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let Some(page) = b.pages().find(|p| p.document.key.id == req_id).cloned() else {
            return;
        };
        let is_sealed_managed = page.document.project.as_ref().is_some_and(|project| {
            page.document.state.as_deref() == Some("done") || project.closure.is_some()
        });
        if is_sealed_managed {
            return;
        }
        let vault = b.data.vault.clone();
        let existing = b.available_tags().to_vec();
        self.open_tag_editor_dialog(page, vault, existing, true, w, cx);
    }

    /// 通用 Markdown 文档业务标签编辑弹窗（需求与文档视图共用，保存时直接写入 YAML Frontmatter `tags`）。
    pub(in crate::preview) fn open_tag_editor_dialog(
        &self,
        page: Arc<Page>,
        vault: LocalVault,
        existing: Vec<(String, usize)>,
        from_work: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = page.document.tags.join(", ");
        let input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("逗号分隔，如：报工, 质检, PDA（留空清空标签）")
                .default_value(initial)
        });
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let title_id = page.document.key.id.clone();
        let title_text = page.document.title.clone();
        let path_text = page.path.display().to_string();
        w.open_alert_dialog(cx, move |d, _, cx| {
            let input_save = input.clone();
            let input_chips = input.clone();
            let o_save = owner.clone();
            let v_save = vault.clone();
            let p_save = page.clone();
            let mut body = v_flex()
                .w_full()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(format!("{title_id} · {title_text}")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .whitespace_normal()
                                .child(
                                    "保存后将直接写入该 Markdown 文档的 YAML Frontmatter（tags 字段），并同步用于侧栏多选筛选与关联推荐。",
                                ),
                        )
                        .child(
                            div()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(path_text.clone()),
                        ),
                )
                .child(Input::new(&input).small().cleanable(true));
            if !existing.is_empty() {
                let mut chips = h_flex().flex_wrap().gap_1p5();
                for (idx, (tag, count)) in existing.iter().enumerate() {
                    let t_toggle = tag.clone();
                    let inp = input_chips.clone();
                    let active = input_chips
                        .read(cx)
                        .value()
                        .split([',', '，', ';', '；'])
                        .any(|part| part.trim().eq_ignore_ascii_case(&t_toggle));
                    chips = chips.child(
                        shell::pill(
                            SharedString::from(format!("dlg-tag-{idx}")),
                            format!("{tag} ({count})"),
                            active,
                        )
                        .on_click(move |_, w, cx| {
                            inp.update(cx, |state, cx| {
                                let mut list = gitspace_domain::documents::normalize_tags(
                                    state
                                        .value()
                                        .split([',', '，', ';', '；'])
                                        .map(str::to_owned),
                                );
                                if let Some(pos) =
                                    list.iter().position(|x| x.eq_ignore_ascii_case(&t_toggle))
                                {
                                    list.remove(pos);
                                } else {
                                    list.push(t_toggle.clone());
                                }
                                state.set_value(list.join(", "), w, cx);
                            });
                        }),
                    );
                }
                body = body.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("点击既有业务标签快速切换："),
                        )
                        .child(
                            div()
                                .id("dlg-tag-chips-scroll")
                                .max_h(px(140.))
                                .overflow_y_scroll()
                                .child(chips),
                        ),
                );
            }
            d.width(px(520.)).title("编辑文档业务标签").child(body).footer(
                DialogFooter::new().child(back()).child(
                    Button::new("save-req-tags")
                        .small()
                        .primary()
                        .label("写入文档并保存")
                        .on_click(move |_, w, cx| {
                            let raw = input_save.read(cx).value().to_string();
                            let tags = gitspace_domain::documents::normalize_tags(
                                raw.split([',', '，', ';', '；']).map(str::to_owned),
                            );
                            w.close_dialog(cx);
                            let _ = o_save.update(cx, |v, cx| {
                                if v.ticket != ticket || v.busy() {
                                    return;
                                }
                                let vault = v_save.clone();
                                let page = p_save.clone();
                                let doc_id = page.document.key.id.clone();
                                let tags_for_run = tags.clone();
                                v.run("保存文档业务标签", None, w, cx, move |_| {
                                    gitspace_application::documents::set_document_tags(
                                        &vault,
                                        page,
                                        &tags_for_run,
                                    )
                                    .map_err(|e| match e {
                                        SaveError::Refused(e) => e,
                                        SaveError::Conflict(_) => {
                                            io::Error::other("文档原文已变化，请重读")
                                        }
                                    })?;
                                    if from_work {
                                        load(vault, false)
                                    } else {
                                        let shelf = vault.refresh(None, false).map(Arc::new)?;
                                        Ok(crate::preview::documents::Response::Updated(
                                            Ok(shelf),
                                            Some(doc_id),
                                        )
                                        .outcome())
                                    }
                                });
                            });
                        }),
                ),
            )
        });
    }
}

/// 关闭只读预览，不消耗确认计划。
fn back() -> Button {
    Button::new("round-back")
        .small()
        .label("返回")
        .on_click(|_, w, cx| w.close_dialog(cx))
}
