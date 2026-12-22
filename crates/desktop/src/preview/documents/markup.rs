//! 属性头与正文使用同一份缓冲。归档须核准最终路径与完整文本。
use super::*;
use gitspace_domain::{
    documents::Document,
    editor::{merge, preserve},
};
use gpui_kit::component::input::{Input, Textarea};

impl Editor {
    /// YAML 里的未知字段与注释必须在表单往返后原样保留；脚本文档直接返回原始缓冲。
    pub(super) fn local(&self, desk: &Desk, cx: &App) -> Result<String, String> {
        let original = self.before.as_ref().ok_or("无文档原文")?;
        if self.mode == EditorMode::Script || !original.document.format.is_markdown() {
            return Ok(self.raw.read(cx).value().to_string());
        }
        let layout = desk.opened.vault.layout();
        let raw = preserve(&original.raw, &self.raw.read(cx).value())?;
        if self.yaml {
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
        let can_write_tags = original.document.kind != Kind::Project
            && original.document.project.as_ref().is_none_or(|proj| {
                original.document.state.as_deref() != Some("done") && proj.closure.is_none()
            });
        if can_write_tags && parsed.document.tags != next_tags {
            Document::upsert_tags(&edited, layout, &next_tags)
        } else {
            Ok(edited)
        }
    }
}
impl WorkspacePreview {
    /// 先完成全部解析再切换，错误 YAML 留在原编辑器内。合并仅载入建议。
    pub(super) fn change_markup(&mut self, combine: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        let Some(editor) = &desk.editor else { return };
        let Some(original) = editor.before.as_ref() else {
            return;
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
                return Ok((merge(&original.raw, &raw, &disk), latest));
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
                return;
            }
        };
        let Some(editor) = &mut desk.editor else {
            return;
        };
        if combine {
            editor.before = Some(Arc::new(page));
            editor.conflict = None;
            editor.yaml = true;
        } else {
            if editor.yaml {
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
        }
        editor
            .raw
            .update(cx, |s, cx| s.set_value(text.replace("\r\n", "\n"), w, cx));
        self.error = None;
        cx.notify();
    }

    /// 归档内容由用户提炼。沿用标准 ID 校验和本区目录规则。
    pub(super) fn begin_archive(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.desk else { return };
        let Some(page) = d.page().cloned() else {
            return;
        };
        let id = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("知识 ID")
                .default_value(Draft::suggested_id())
        });
        let title = cx.new(|cx| InputState::new(w, cx).placeholder("知识标题"));
        let body = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(6)
                .placeholder("提炼可复用的结论和适用条件，来源双链将自动补入")
        });
        let owner = cx.weak_entity();
        let vault = d.opened.vault.clone();
        let shelf = d.opened.shelf.clone();
        w.open_dialog(cx, move |dialog, _, _| {
            let (i, t, b) = (id.clone(), title.clone(), body.clone());
            let (owner, source, vault, shelf) =
                (owner.clone(), page.clone(), vault.clone(), shelf.clone());
            dialog
                .title("从需求归档知识")
                .child(Input::new(&id))
                .child(Input::new(&title))
                .child(Textarea::new(&body))
                .footer(
                    DialogFooter::new().child(
                        Button::new("preview-knowledge")
                            .small()
                            .primary()
                            .label("预览归档")
                            .on_click(move |_, w, cx| {
                                let id = i.read(cx).value().trim().to_owned();
                                let title = t.read(cx).value().to_string();
                                let text = b.read(cx).value().to_string();
                                let proposal =
                                    editing::archive(&vault, source.clone(), id, title, text)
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
                                                title: "请核对归档内容".into(),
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
                                .label("确认归档")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let (vault, shelf, p) =
                                        (vault.clone(), shelf.clone(), proposal.clone());
                                    let _ = owner.update(cx, |view, cx| {
                                        view.run("归档知识", None, w, cx, move |_| {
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
