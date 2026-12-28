//! 属性头与正文使用同一份缓冲；支持块级冲突逐项裁决与统一的「沉淀为知识」流程。
use super::*;
use gitspace_domain::{
    documents::Document,
    editor::{merge_detailed, preserve},
};
use gpui_kit::component::input::{Input, Textarea, TextareaState};
use std::{cell::RefCell, rc::Rc};

/// 冲突裁决中每个重叠冲突块的用户选择。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HunkChoice {
    Local,
    Disk,
    Both,
}

impl Editor {
    /// YAML 里的未知字段与注释必须在表单往返后原样保留；脚本文档或源码模式直接返回原始缓冲。
    pub(super) fn local(&self, desk: &Desk, cx: &App) -> Result<String, String> {
        let original = self.before.as_ref().ok_or("无文档原文")?;
        if self.mode == EditorMode::Script || original.document.format.is_script() {
            return Ok(self.raw.read(cx).value().to_string());
        }
        if original.document.format.is_image() {
            return Err("图片文件不支持文本编辑".into());
        }
        let layout = desk.opened.vault.layout();
        let raw = preserve(&original.raw, &self.raw.read(cx).value())?;
        if self.yaml || self.view_mode == DocViewMode::Source {
            return Ok(raw);
        }
        let title = self.title.read(cx).value().to_string();
        let parsed = Page::parse(
            original.document.key.workspace,
            layout,
            original.path.clone(),
            raw.clone().into(),
        )?;
        let edited = Document::edit_for(
            &original.path,
            &raw,
            layout,
            &Changes {
                title: (parsed.document.title != title).then_some(title),
                body: Some(self.body.read(cx).value().to_string()),
            },
        )?;
        let next_tags = gitspace_domain::documents::normalize_tags(
            self.tags
                .read(cx)
                .value()
                .split([',', '，', ';', '；'])
                .map(str::to_owned),
        );
        if original.document.write_policy.is_writable() && parsed.document.tags != next_tags {
            Document::upsert_tags(&edited, layout, &next_tags)
        } else {
            Ok(edited)
        }
    }
}

/// 根据每处冲突块的选择重新组装无冲突标记的合并文本。
fn assemble_resolved_merge(
    base_text: &str,
    conflicts: &[gitspace_domain::editor::ConflictHunk],
    choices: &[HunkChoice],
) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    let mut hunk_idx = 0usize;
    let lines: Vec<&str> = base_text.split_inclusive('\n').collect();
    while pos < lines.len() {
        let line = lines[pos];
        if line.trim_end_matches(['\r', '\n']) == "<<<<<<< GitSpace Local" {
            let mut sep = None;
            let mut end = None;
            let mut j = pos + 1;
            while j < lines.len() {
                let t = lines[j].trim_end_matches(['\r', '\n']);
                if t == "======= GitSpace" && sep.is_none() {
                    sep = Some(j);
                } else if t == ">>>>>>> GitSpace Disk" {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            if let (Some(sep_i), Some(end_i)) = (sep, end) {
                let choice = choices.get(hunk_idx).copied().unwrap_or(HunkChoice::Both);
                let hunk = conflicts.get(hunk_idx);
                match choice {
                    HunkChoice::Local => {
                        if let Some(h) = hunk {
                            out.push_str(&h.local);
                        } else {
                            out.push_str(&lines[pos + 1..sep_i].concat());
                        }
                    }
                    HunkChoice::Disk => {
                        if let Some(h) = hunk {
                            out.push_str(&h.disk);
                        } else {
                            out.push_str(&lines[sep_i + 1..end_i].concat());
                        }
                    }
                    HunkChoice::Both => {
                        if let Some(h) = hunk {
                            out.push_str(&h.local);
                            if !h.local.is_empty() && !h.local.ends_with('\n') {
                                out.push('\n');
                            }
                            out.push_str(&h.disk);
                        } else {
                            out.push_str(&lines[pos + 1..sep_i].concat());
                            out.push_str(&lines[sep_i + 1..end_i].concat());
                        }
                    }
                }
                hunk_idx += 1;
                pos = end_i + 1;
                continue;
            }
        }
        out.push_str(line);
        pos += 1;
    }
    out
}

impl WorkspacePreview {
    /// 先完成全部解析再切换，错误 YAML 留在原编辑器内。智能三方合并仅载入建议不写盘。
    /// 返回是否成功切换。
    pub(super) fn change_markup(
        &mut self,
        combine: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy() {
            return false;
        }
        let Some(desk) = &mut self.desk else {
            return false;
        };
        let Some(editor) = &desk.editor else {
            return false;
        };
        let Some(original) = editor.before.as_ref() else {
            return false;
        };
        let vault = &desk.opened.vault;
        let prepare = || -> Result<_, String> {
            let raw = editor.local(desk, cx)?;
            let parse = |text: Arc<str>| {
                Page::parse(
                    vault.workspace(),
                    vault.layout(),
                    original.path.clone(),
                    text,
                )
            };
            if combine {
                let disk = editor
                    .conflict
                    .as_ref()
                    .and_then(|c| c.disk.clone())
                    .ok_or("无可用磁盘版")?;
                let latest = parse(disk.clone())?;
                if latest.document.key != original.document.key {
                    return Err("文档身份已变化".into());
                }
                return Ok((merge_detailed(&original.raw, &raw, &disk).text, latest));
            }
            Document::check_edit_for(&original.path, &original.raw, &raw, vault.layout())?;
            let page = parse(raw.clone().into())?;
            Ok((raw, page))
        };
        let (text, page) = match prepare() {
            Ok(value) => value,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return false;
            }
        };
        let Some(editor) = &mut desk.editor else {
            return false;
        };
        if combine {
            editor.before = Some(Arc::new(page));
            editor.conflict = None;
            editor.disk_changed = false;
            editor.yaml = true;
            editor.view_mode = DocViewMode::Source;
        } else {
            if editor.yaml || editor.view_mode == DocViewMode::Source {
                editor
                    .title
                    .update(cx, |s, cx| s.set_value(page.document.title.clone(), w, cx));
                editor.tags.update(cx, |s, cx| {
                    s.set_value(page.document.tags.join(", "), w, cx)
                });
                editor.body.update(cx, |s, cx| {
                    s.set_value(page.body().replace("\r\n", "\n"), w, cx)
                });
            }
            editor.yaml = !editor.yaml;
            if editor.yaml {
                editor.view_mode = DocViewMode::Source;
            } else {
                editor.view_mode = DocViewMode::Split;
            }
        }
        editor
            .raw
            .update(cx, |s, cx| s.set_value(text.replace("\r\n", "\n"), w, cx));
        editor.dirty = true;
        self.error = None;
        desk.schedule_split_preview(cx);
        desk.schedule_autosave(cx);
        cx.notify();
        true
    }

    /// 块级冲突裁决器：按重叠块逐项选择「采纳本地 / 采纳磁盘 / 保留两者」，并保留原始三版兜底入口。
    pub(super) fn show_conflict_resolver(
        &mut self,
        conflict: Conflict,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(disk) = conflict.disk.clone() else {
            Self::show_versions(&conflict, w, cx);
            return;
        };
        let outcome = merge_detailed(&conflict.opened, &conflict.local, &disk);
        if outcome.conflicts.is_empty() {
            let clean = outcome.text;
            let owner = cx.weak_entity();
            let disk_clone = disk.clone();
            w.open_alert_dialog(cx, move |dialog, _, _| {
                let owner = owner.clone();
                let clean = clean.clone();
                let disk_apply = disk_clone.clone();
                dialog
                    .title("可无冲突自动合并")
                    .description(
                        "本地改动与磁盘改动互不重叠，是否直接载入合并结果到编辑器（不立即写盘）？",
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                Button::new("merge-cancel")
                                    .small()
                                    .label("取消")
                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                            )
                            .child(
                                Button::new("merge-apply-clean")
                                    .small()
                                    .primary()
                                    .label("应用合并结果")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let _ = owner.update(cx, |v, cx| {
                                            v.apply_resolved_merge_text(&disk_apply, &clean, w, cx);
                                        });
                                    }),
                            ),
                    )
            });
            return;
        }

        let choices = Rc::new(RefCell::new(vec![
            HunkChoice::Both;
            outcome.conflicts.len()
        ]));
        let merged_text = Rc::new(outcome.text);
        let hunks = Rc::new(outcome.conflicts);
        let conflict_for_raw = conflict.clone();
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let mut list_inner = v_flex().w_full().min_w_0().gap_3();
            for (idx, hunk) in hunks.iter().enumerate() {
                let cur = choices
                    .borrow()
                    .get(idx)
                    .copied()
                    .unwrap_or(HunkChoice::Both);
                let mut btns = h_flex().gap_1().items_center();
                for (choice, label_txt) in [
                    (HunkChoice::Local, "采纳本地"),
                    (HunkChoice::Disk, "采纳磁盘"),
                    (HunkChoice::Both, "保留两者"),
                ] {
                    let c_ref = Rc::clone(&choices);
                    let active = cur == choice;
                    let mut b = Button::new(("hunk-choice", idx * 10 + choice as usize))
                        .xsmall()
                        .label(label_txt);
                    b = if active { b.primary() } else { b.outline() };
                    btns = btns.child(b.on_click(move |_, _, cx| {
                        if let Some(slot) = c_ref.borrow_mut().get_mut(idx) {
                            *slot = choice;
                        }
                        cx.refresh_windows();
                    }));
                }
                let card = v_flex()
                    .w_full()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.18))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(
                                format!(
                                    "冲突块 #{}（基准行 {}–{}）",
                                    idx + 1,
                                    hunk.base_start_line,
                                    hunk.base_end_line
                                ),
                            ))
                            .child(btns),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_stretch()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .p_2()
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(t.primary.opacity(0.35))
                                    .bg(t.primary.opacity(0.06))
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(t.primary)
                                            .child("本地编辑版"),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_x_hidden()
                                            .text_xs()
                                            .font_family(t.mono_font_family.clone())
                                            .whitespace_normal()
                                            .child(if hunk.local.is_empty() {
                                                "（已删除）".to_owned()
                                            } else {
                                                hunk.local.clone()
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .p_2()
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(t.warning.opacity(0.35))
                                    .bg(t.warning.opacity(0.06))
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(t.warning)
                                            .child("当前磁盘版"),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_x_hidden()
                                            .text_xs()
                                            .font_family(t.mono_font_family.clone())
                                            .whitespace_normal()
                                            .child(if hunk.disk.is_empty() {
                                                "（已删除）".to_owned()
                                            } else {
                                                hunk.disk.clone()
                                            }),
                                    ),
                            ),
                    );
                list_inner = list_inner.child(card.flex_shrink_0());
            }
            let list = div()
                .id("conflict-hunks-scroll")
                .w_full()
                .max_h(px(420.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(list_inner);

            let raw_copy = conflict_for_raw.clone();
            let o_apply = owner.clone();
            let disk_apply = disk.clone();
            let base_merged = Rc::clone(&merged_text);
            let hunks_apply = Rc::clone(&hunks);
            let choices_apply = Rc::clone(&choices);
            dialog
                .w(px(760.))
                .title(format!("智能三方合并 · {} 处冲突", hunks.len()))
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_xs().text_color(t.muted_foreground).child(
                            "未冲突改动已自动合并；确认裁决后仅载入编辑器，仍需 ⌘S 保存落盘。",
                        ))
                        .child(list),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("conflict-show-raw")
                                .small()
                                .ghost()
                                .label("查看原始三版")
                                .on_click(move |_, w, cx| {
                                    Self::show_versions(&raw_copy, w, cx);
                                }),
                        )
                        .child(
                            Button::new("conflict-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("conflict-apply")
                                .small()
                                .primary()
                                .label("应用合并结果到编辑器")
                                .on_click(move |_, w, cx| {
                                    let resolved = assemble_resolved_merge(
                                        &base_merged,
                                        &hunks_apply,
                                        &choices_apply.borrow(),
                                    );
                                    w.close_dialog(cx);
                                    let _ = o_apply.update(cx, |v, cx| {
                                        v.apply_resolved_merge_text(&disk_apply, &resolved, w, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 将裁决后的合并结果写回当前编辑器，并把打开版基准推进到最新磁盘版。
    pub(super) fn apply_resolved_merge_text(
        &mut self,
        disk: &Arc<str>,
        resolved: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &mut self.desk else { return };
        let Some(editor) = &mut desk.editor else {
            return;
        };
        let Some(orig) = editor.before.as_ref() else {
            return;
        };
        let vault = &desk.opened.vault;
        let Ok(disk_page) = Page::parse(
            vault.workspace(),
            vault.layout(),
            orig.path.clone(),
            disk.clone(),
        ) else {
            self.error = Some("磁盘版解析失败，已保留本地编辑".into());
            cx.notify();
            return;
        };
        if disk_page.document.key != orig.document.key {
            self.error = Some("磁盘文档身份已变化，已保留本地编辑".into());
            cx.notify();
            return;
        }
        let stamp = vault.check_file_stamp(&disk_page.path).ok();
        let parsed_resolved = Page::parse(
            vault.workspace(),
            vault.layout(),
            orig.path.clone(),
            Arc::from(resolved.to_owned()),
        )
        .ok();
        editor.before = Some(Arc::new(disk_page));
        editor.opened_stamp = stamp;
        editor.conflict = None;
        editor.disk_changed = false;
        editor.dirty = true;
        editor.raw.update(cx, |s, cx| {
            s.set_value(resolved.replace("\r\n", "\n"), w, cx)
        });
        if let Some(p) = parsed_resolved {
            editor
                .title
                .update(cx, |s, cx| s.set_value(p.document.title.clone(), w, cx));
            editor
                .tags
                .update(cx, |s, cx| s.set_value(p.document.tags.join(", "), w, cx));
            editor.body.update(cx, |s, cx| {
                s.set_value(p.body().replace("\r\n", "\n"), w, cx)
            });
        } else {
            editor.yaml = true;
            editor.view_mode = DocViewMode::Source;
        }
        self.receipt = Some("已应用合并结果到编辑器，请核对后按 ⌘S 保存".into());
        self.error = None;
        desk.schedule_split_preview(cx);
        desk.schedule_autosave(cx);
        cx.notify();
    }

    /// 统一「沉淀为知识」弹窗（合并原「归档知识」与「晋升为知识」双入口，后台异步写入）。
    pub(super) fn begin_archive(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.desk else { return };
        let Some(page) = d.page().cloned() else {
            return;
        };
        let req_id_opt =
            (page.document.kind == Kind::Requirement).then(|| page.document.key.id.clone());
        let prefill = req_id_opt
            .as_deref()
            .and_then(|rid| {
                d.req_artifacts
                    .get(rid)
                    .filter(|a| a.has_handoff)
                    .and_then(|_| d.opened.vault.read_requirement_handoff(rid).ok().flatten())
            })
            .unwrap_or_default();
        let id = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("知识 ID")
                .default_value(Draft::suggested_id())
        });
        let title = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("知识标题（如：索引分层与缓存方案）")
                .default_value(format!("{} · 沉淀", page.document.title))
        });
        let slug = cx
            .new(|cx| InputState::new(w, cx).placeholder("可选简称（用于文件名，留空按标题推导）"));
        let tags = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("可选业务标签，逗号分隔")
                .default_value(page.document.tags.join(", "))
        });
        let body = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(8)
                .default_value(prefill)
                .placeholder("提炼可长期复用的结论、约束和适用条件，来源双链将自动补入")
        });
        let owner = cx.weak_entity();
        let vault = d.opened.vault.clone();
        let shelf = d.opened.shelf.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let (i, t, sl, tg, b) = (
                id.clone(),
                title.clone(),
                slug.clone(),
                tags.clone(),
                body.clone(),
            );
            let (owner, source, vault, shelf) =
                (owner.clone(), page.clone(), vault.clone(), shelf.clone());
            dialog
                .width(px(620.))
                .title("沉淀为知识文档")
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(
                                    gpui_kit::component::ActiveTheme::theme(cx).muted_foreground,
                                )
                                .child(format!(
                                    "基于「{}」新建知识文档并自动保留反向双链。",
                                    page.document.title
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&id).small()))
                                .child(div().w(px(200.)).child(Input::new(&slug).small())),
                        )
                        .child(Input::new(&title).small())
                        .child(Input::new(&tags).small())
                        .child(Textarea::new(&body).h(px(200.))),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-promote")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("preview-knowledge")
                                .small()
                                .primary()
                                .label("预览并创建")
                                .on_click(move |_, w, cx| {
                                    let id = i.read(cx).value().trim().to_owned();
                                    let title = t.read(cx).value().to_string();
                                    let slug_raw = sl.read(cx).value().trim().to_owned();
                                    let tags_vec = gitspace_domain::documents::normalize_tags(
                                        tg.read(cx)
                                            .value()
                                            .split([',', '，', ';', '；'])
                                            .map(str::to_owned),
                                    );
                                    let text = b.read(cx).value().to_string();
                                    let proposal = editing::promote_knowledge_plan(
                                        &vault,
                                        source.clone(),
                                        id,
                                        title,
                                        (!slug_raw.is_empty()).then_some(slug_raw),
                                        tags_vec,
                                        text,
                                    )
                                    .and_then(|p| {
                                        p.checked(&shelf.library)?;
                                        Ok(p)
                                    });
                                    match proposal {
                                        Ok(plan) => {
                                            w.close_dialog(cx);
                                            let _ = owner.update(cx, |view, cx| {
                                                view.show_documents(
                                                    Response::Archive(Box::new(plan)),
                                                    w,
                                                    cx,
                                                )
                                            });
                                        }
                                        Err(e) => {
                                            let error = e.to_string();
                                            let _ = owner.update(cx, |_, cx| {
                                                cx.emit(WorkspaceEvent::Notify {
                                                    level: spatial::NotifyLevel::Error,
                                                    title: "请核对知识文档内容".into(),
                                                    message: error.clone(),
                                                    action: spatial::NotifyAction::None,
                                                });
                                            });
                                        }
                                    }
                                }),
                        ),
                )
        });
    }

    /// 来源变动、同名或绑定变化均由原文写入器拒绝。
    pub(super) fn confirm_archive(
        &self,
        plan: editing::Archive,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = &self.desk else { return };
        let owner = cx.weak_entity();
        let vault = d.opened.vault.clone();
        let shelf = d.opened.shelf.clone();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (owner, vault, shelf, proposal) =
                (owner.clone(), vault.clone(), shelf.clone(), plan.clone());
            dialog
                .width(px(610.))
                .title("确认新建知识文档")
                .description(plan.proposed.path.display().to_string())
                .child(
                    div()
                        .id("knowledge-preview")
                        .max_h(px(330.))
                        .overflow_y_scroll()
                        .child(plan.proposed.raw.to_string()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-archive")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-archive")
                                .small()
                                .primary()
                                .label("确认写入")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let (vault, shelf, p) =
                                        (vault.clone(), shelf.clone(), proposal.clone());
                                    let _ = owner.update(cx, |view, cx| {
                                        view.run("沉淀知识文档", None, w, cx, move |_| {
                                            let page = vault.archive_knowledge(&p).map_err(
                                                |e| match e {
                                                    SaveError::Refused(e) => e,
                                                    SaveError::Conflict(_) => {
                                                        io::Error::other("目标已存在，未覆盖")
                                                    }
                                                },
                                            )?;
                                            Ok(Response::Updated(
                                                vault.refresh(Some(&shelf), false).map(Arc::new),
                                                Some(page.document.key.id.clone()),
                                            )
                                            .outcome())
                                        })
                                    });
                                }),
                        ),
                )
        });
    }
}
