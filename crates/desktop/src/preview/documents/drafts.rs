//! 正常关窗和显式暂存共用工作区草稿。不会写回文档或仓库。
use super::*;
use editing::{EditorPort, MarkdownDraft};

/// 先在后台复核所有树和文件，成功后才替换视图。
pub(in crate::preview) enum Reply {
    Stored(Box<Drafts>, bool),
    Resume(Option<Arc<Page>>, Option<Box<Restored>>),
}

/// 从实际检出读取，与草稿中的旧版本分别传递。
pub(in crate::preview) struct Restored {
    scope: editing::Scope,
    paths: BTreeSet<PathBuf>,
    files: Vec<editing::File>,
}

impl Desk {
    /// 即使当前 YAML 尚不能解析，也保留输入和旧版，恢复时才提示冲突。
    fn snapshot(&self, cx: &App) -> Drafts {
        Drafts {
            workspace: self.opened.vault.workspace(),
            revision: self.opened.drafts.revision,
            markdown: self.editor.as_ref().map(|e| MarkdownDraft {
                opened: e
                    .before
                    .as_ref()
                    .map(|p| (p.path.clone(), p.raw.to_string())),
                id: e.id.read(cx).value().to_string(),
                title: e.title.read(cx).value().to_string(),
                body: e.body.read(cx).value().to_string(),
                kind: e.kind,
                raw: e
                    .before
                    .as_ref()
                    .map(|_| e.raw.read(cx).value().to_string()),
                yaml: e.yaml,
            }),
            source: self.code.as_ref().and_then(|p| p.snapshot(cx)),
        }
    }
}
impl WorkspacePreview {
    /// 已有备份不静默覆盖。用户可以另行保存本地编辑后再清除旧备份。
    pub(in crate::preview) fn keep_drafts(
        &mut self,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = &self.desk else { return };
        let drafts = d.snapshot(cx);
        if !drafts.present() {
            if let Some(d) = &mut self.desk {
                d.code = None
            }
            if close {
                self.finish_saved_close(true, w, cx);
            }
            cx.notify();
            return;
        }
        if d.opened.drafts.present() {
            self.confirm_backup(drafts, close, w, cx);
        } else {
            self.write_backup(drafts, close, w, cx);
        }
    }

    /// 用户明确替换或清除。比较修订号仍是最终写入条件。
    fn confirm_backup(&self, drafts: Drafts, close: bool, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let (title, action) = if drafts.present() {
            ("以当前编辑替换本区上次暂存？", "替换暂存")
        } else {
            ("删除本区编辑器暂存？", "删除暂存")
        };
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (owner, drafts) = (owner.clone(), drafts.clone());
            dialog
                .title(title)
                .description("原文和源码文件不受影响。旧暂存中的未保存内容将无法恢复。")
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("keep-backup")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-backup")
                                .small()
                                .label(action)
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        v.write_backup(drafts.clone(), close, w, cx)
                                    });
                                }),
                        ),
                )
        });
    }

    /// 保存失败时编辑器和窗口保持原状。
    fn write_backup(
        &mut self,
        drafts: Drafts,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = &self.desk else { return };
        let vault = d.opened.vault.clone();
        self.run("保存本区编辑会话", None, w, cx, move |_| {
            Ok(Response::Draft(Box::new(Reply::Stored(
                Box::new(vault.keep_editor(drafts)?),
                close,
            )))
            .outcome())
        });
    }

    /// 先核验工作区、记录、轮次、建树收据与现有路径。无权写入时仍保留原草稿。
    fn restore_backup(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.editing() {
            return;
        }
        let Some(d) = &self.desk else { return };
        let (vault, shelf, expected) = (
            d.opened.vault.clone(),
            d.opened.shelf.clone(),
            d.opened.drafts.revision,
        );
        let catalog = self.session.catalog.clone();
        self.run("核对草稿和当前树", None, w, cx, move |db| {
            let drafts = vault.editor_drafts()?;
            if expected != drafts.revision {
                return Err(io::Error::other("会话已更新，请重新打开文档视图"));
            }
            let original = if let Some(m) = &drafts.markdown
                && let Some((path, raw)) = &m.opened
            {
                let page = Page::parse(
                    vault.workspace(),
                    vault.layout(),
                    path.clone(),
                    raw.clone().into(),
                )
                .map_err(io::Error::other)?;
                if page.document.key.id != m.id || page.document.kind != m.kind {
                    return Err(io::Error::other("文档身份不符"));
                }
                Some(Arc::new(page))
            } else {
                None
            };
            let tree = if let Some(s) = drafts.source {
                let page = shelf
                    .library
                    .find(&s.key)
                    .cloned()
                    .ok_or_else(|| io::Error::other("原需求已失效"))?;
                let port = LocalWorkspace::new(db, catalog);
                let scope = editing::scope(&port, page, &s.repo)?;
                if scope.page.document.round != Some(s.round) || scope.tree.receipt != s.receipt {
                    return Err(io::Error::other("轮次或任务树已变，请复制草稿后另行核对"));
                }
                let paths = port.paths(&scope)?;
                let files = s
                    .tabs
                    .iter()
                    .map(|b| port.file(&scope, &b.path))
                    .collect::<io::Result<_>>()?;
                Some(Box::new(Restored {
                    scope,
                    paths,
                    files,
                }))
            } else {
                None
            };
            Ok(Response::Draft(Box::new(Reply::Resume(original, tree))).outcome())
        });
    }

    /// 草稿保留到显式删除，恢复不会消费唯一备份。
    pub(super) fn show_draft(&mut self, reply: Reply, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.desk else { return };
        match reply {
            Reply::Stored(saved, close) => {
                let changed = saved.present()
                    && d.snapshot(cx)
                        != (Drafts {
                            revision: d.opened.drafts.revision,
                            ..(*saved).clone()
                        });
                d.opened.drafts = saved;
                if changed {
                    self.error = Some("暂存期间编辑已变化，已保留窗口，请重新暂存".into());
                } else {
                    d.editor = None;
                    d.code = None;
                    if close {
                        self.finish_saved_close(true, w, cx);
                    } else {
                        self.refresh_documents(true, false, w, cx)
                    }
                }
            }
            Reply::Resume(before, tree) => {
                if let Some(m) = &d.opened.drafts.markdown {
                    d.selected = Some(m.id.clone());
                    let conflict = before.as_ref().and_then(|p| {
                        let now = d.opened.shelf.library.find(&p.document.key);
                        if now.is_some_and(|v| v.version == p.version) {
                            return None;
                        }
                        Some(Conflict {
                            opened: p.raw.clone(),
                            disk: now.map(|v| v.raw.clone()),
                            local: m.raw.clone().unwrap_or_default().into(),
                        })
                    });
                    let is_script = before
                        .as_ref()
                        .is_some_and(|p| !p.document.format.is_markdown());
                    let tags_default = before
                        .as_ref()
                        .map(|p| p.document.tags.join(", "))
                        .unwrap_or_default();
                    d.editor = Some(Editor {
                        mode: if is_script {
                            EditorMode::Script
                        } else {
                            EditorMode::Markdown
                        },
                        before,
                        kind: m.kind,
                        target_dir: None,
                        owner_req: None,
                        filename: cx.new(|cx| InputState::new(w, cx).placeholder("文件名")),
                        extension: cx.new(|cx| {
                            InputState::new(w, cx).default_value(if is_script {
                                "sql"
                            } else {
                                "md"
                            })
                        }),
                        yaml: m.yaml || is_script,
                        conflict,
                        id: cx.new(|cx| InputState::new(w, cx).default_value(m.id.clone())),
                        title: cx.new(|cx| InputState::new(w, cx).default_value(m.title.clone())),
                        slug: cx.new(|cx| {
                            InputState::new(w, cx).placeholder(
                                "可选简短需求概述（如：工作树中文简述；留空按标题推导）",
                            )
                        }),
                        tags: cx.new(|cx| {
                            InputState::new(w, cx)
                                .placeholder("逗号分隔，写入文档 Frontmatter tags（如：MES, 报工）")
                                .default_value(tags_default)
                        }),
                        body: cx.new(|cx| {
                            TextareaState::new(w, cx)
                                .rows(12)
                                .default_value(m.body.clone())
                        }),
                        raw: cx.new(|cx| {
                            EditorState::new(w, cx)
                                .line_number(true)
                                .searchable(true)
                                .default_value(m.raw.clone().unwrap_or_default())
                        }),
                    });
                    if let Some(e) = &d.editor
                        && e.conflict.is_some()
                        && let Ok(text) = e.local(d, cx)
                        && let Some(c) = d.editor.as_mut().and_then(|e| e.conflict.as_mut())
                    {
                        c.local = text.into();
                    }
                }
                if let (Some(t), Some(s)) = (tree, &d.opened.drafts.source) {
                    d.selected = Some(s.key.id.clone());
                    let mut pane = code::Pane::new(t.scope, t.paths, s.filter.clone(), w, cx);
                    for (file, b) in t.files.into_iter().zip(&s.tabs) {
                        pane.add(file, Some(b), w, cx)
                    }
                    pane.select(s.current, w, cx);
                    d.code = Some(pane);
                    if d.editor.is_some() {
                        self.pinned = Some(true)
                    }
                }
            }
        }
        cx.notify();
    }

    /// 未挂回旧树时仍可逐份取回本地文本。
    fn backup_copy(&self, w: &mut Window, cx: &mut App) {
        let Some(d) = &self.desk else { return };
        let mut text = String::new();
        if let Some(m) = &d.opened.drafts.markdown {
            text.push_str(&format!(
                "{}\n{}\n{}\n{}\n",
                m.id,
                m.title,
                m.body,
                m.raw.as_deref().unwrap_or_default()
            ));
        }
        if let Some(s) = &d.opened.drafts.source {
            for b in &s.tabs {
                text.push_str(&format!(
                    "\n{} · {}\n{}\n",
                    s.repo,
                    b.path.display(),
                    b.local
                ))
            }
        }
        Self::show_raw("本区暂存 · 仅供复制".into(), text.into(), w, cx);
    }

    /// 编辑器入口共用一个暂存位置和一组动作。
    pub(super) fn draft_bar(&self, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let bar = shell::toolbar(cx);
        if self.editing() {
            bar.child(
                Button::new("save-backup")
                    .small()
                    .outline()
                    .label("暂存编辑并返回")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.keep_drafts(false, w, cx))),
            )
        } else {
            bar.child(
                Button::new("restore-backup")
                    .small()
                    .outline()
                    .label("恢复暂存")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.restore_backup(w, cx))),
            )
            .child(
                Button::new("copy-backup")
                    .small()
                    .ghost()
                    .label("查看")
                    .on_click(cx.listener(|v, _, w, cx| v.backup_copy(w, cx))),
            )
            .child(
                Button::new("drop-backup")
                    .small()
                    .ghost()
                    .label("删除")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(d) = &v.desk {
                            let mut empty = Drafts::empty(d.opened.vault.workspace());
                            empty.revision = d.opened.drafts.revision;
                            v.confirm_backup(empty, false, w, cx)
                        }
                    })),
            )
        }
    }
}
