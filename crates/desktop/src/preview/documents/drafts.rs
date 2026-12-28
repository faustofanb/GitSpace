//! 多文档独立草稿缓冲与 2 秒静默自动暂存。
//! 自动暂存仅写入 `editor-drafts.json`，绝不静默覆盖原始 Markdown 或污染 Git 工作树。
use super::*;
use editing::{EditorPort, MarkdownDraft};

/// 先在后台复核所有树和文件，成功后才替换视图。
pub(in crate::preview) enum Reply {
    Stored(Box<Drafts>, bool),
    Resume(
        Option<Arc<Page>>,
        BTreeMap<String, Arc<Page>>,
        Option<Box<Restored>>,
    ),
}

/// 从实际检出读取，与草稿中的旧版本分别传递。
pub(in crate::preview) struct Restored {
    scope: editing::Scope,
    paths: BTreeSet<PathBuf>,
    files: Vec<editing::File>,
}

/// 将单个 `Editor` 序列化为完整 `MarkdownDraft`（保留新建目标目录、标签、视图模式等）。
fn snapshot_editor(e: &Editor, cx: &App) -> MarkdownDraft {
    let view_mode = match e.view_mode {
        DocViewMode::Reading => "reading",
        DocViewMode::Split => "split",
        DocViewMode::Source => "source",
    };
    let mode = match e.mode {
        EditorMode::Markdown => "markdown",
        EditorMode::Script => "script",
    };
    let slug_raw = e.slug.read(cx).value().trim().to_owned();
    let tags = gitspace_domain::documents::normalize_tags(
        e.tags
            .read(cx)
            .value()
            .split([',', '，', ';', '；'])
            .map(str::to_owned),
    );
    let fname = e.filename.read(cx).value().trim().to_owned();
    let ext = e.extension.read(cx).value().trim().to_owned();
    MarkdownDraft {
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
        slug: slug_raw,
        tags,
        mode: mode.to_owned(),
        target_dir: e.target_dir.clone(),
        owner_req: e.owner_req.clone(),
        filename: fname,
        extension: ext,
        view_mode: view_mode.to_owned(),
        scroll_y: f32::from(e.body.read(cx).scroll_offset().y) as i64,
    }
}

impl Desk {
    /// 判断指定文档 ID 当前是否存在未保存草稿（含激活编辑器与后台多文档缓冲）。
    pub(super) fn is_doc_dirty(&self, id: &str) -> bool {
        if let Some(e) = &self.editor
            && e.dirty
            && e.before.as_ref().is_some_and(|p| p.document.key.id == id)
        {
            return true;
        }
        self.draft_buffers.get(id).is_some_and(|e| e.dirty)
    }

    /// 即使当前 YAML 尚不能解析，也保留全部输入缓冲与打开版基准，恢复时才提示冲突。
    fn snapshot(&self, cx: &App) -> Drafts {
        let mut multi_markdown = BTreeMap::new();
        for (k, buf) in &self.draft_buffers {
            if buf.dirty {
                multi_markdown.insert(k.clone(), snapshot_editor(buf, cx));
            }
        }
        let primary = self.editor.as_ref().map(|e| snapshot_editor(e, cx));
        Drafts {
            workspace: self.opened.vault.workspace(),
            revision: self.opened.drafts.revision,
            markdown: primary,
            multi_markdown,
            source: self.code.as_ref().and_then(|p| p.snapshot(cx)),
        }
    }

    /// 按全局偏好安排空闲静默自动暂存：仅更新 `editor-drafts.json`，不修改原文或 Git 树。
    pub(super) fn schedule_autosave(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.autosave_task = None;
        self.autosave_gen = self.autosave_gen.wrapping_add(1);
        if !self.autosave_enabled {
            self.autosave_status = Some("未保存修改（自动暂存已关闭）".into());
            return;
        }
        let delay_secs = u64::from(self.autosave_delay_secs.clamp(1, 30));
        self.autosave_status = Some("未保存修改（待自动暂存…）".into());
        let expected_ws = self.opened.vault.workspace();
        self.autosave_task = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(delay_secs))
                .await;
            let payload = owner
                .update(cx, |view, cx| {
                    if view.workspace_key() != Some(expected_ws) {
                        return None;
                    }
                    let desk = view.desk.as_mut()?;
                    if desk.autosave_in_flight {
                        return None;
                    }
                    let drafts = desk.snapshot(cx);
                    if !drafts.present() {
                        return None;
                    }
                    desk.autosave_in_flight = true;
                    Some((desk.opened.vault.clone(), drafts, desk.autosave_gen))
                })
                .ok()
                .flatten();
            let Some((vault, drafts, save_gen)) = payload else {
                return;
            };
            let result = cx
                .background_spawn(async move { vault.keep_editor(drafts) })
                .await;
            let _ = owner.update(cx, |view, cx| {
                if view.workspace_key() != Some(expected_ws) {
                    return;
                }
                let need_resync = {
                    let Some(desk) = &mut view.desk else { return };
                    desk.autosave_in_flight = false;
                    match result {
                        Ok(saved) => {
                            *desk.opened.drafts = saved;
                            if desk.autosave_gen == save_gen {
                                desk.autosave_own_revision = true;
                                desk.autosave_status = Some("草稿已自动暂存".into());
                            }
                        }
                        Err(e) => {
                            if desk.autosave_gen == save_gen {
                                desk.autosave_status = Some(format!("自动暂存失败 · {e}"));
                            }
                        }
                    }
                    std::mem::take(&mut desk.pending_draft_sync)
                };
                if need_resync {
                    view.sync_drafts_to_disk_quiet(cx);
                }
                cx.notify();
            });
        }));
    }

    /// 暂存当前激活的编辑器到 `draft_buffers`（若未改动则直接释放，避免空草稿噪音）。
    pub(super) fn stash_active_editor(&mut self) {
        if let Some(editor) = self.editor.take()
            && editor.dirty
        {
            let key = editor.draft_key.clone();
            self.draft_buffers.insert(key, editor);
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
                d.code = None;
                d.autosave_task = None;
                d.autosave_status = None;
            }
            if close {
                self.finish_saved_close(true, w, cx);
            }
            cx.notify();
            return;
        }
        // 同会话自动暂存或关窗保存直接更新 `editor-drafts.json`，不再向自己弹覆盖确认窗。
        if d.opened.drafts.present() && !close && !d.autosave_own_revision {
            self.confirm_backup(drafts, close, w, cx);
        } else {
            self.write_backup(drafts, close, w, cx);
        }
    }

    /// 显式保存/放弃后将最新草稿快照（无脏草稿则清空）串行同步回 `editor-drafts.json`。
    pub(super) fn sync_drafts_to_disk_quiet(&mut self, cx: &mut Context<Self>) {
        let Some(expected_ws) = self.workspace_key() else {
            return;
        };
        let (vault, drafts) = {
            let Some(d) = &mut self.desk else { return };
            d.autosave_task = None;
            d.autosave_gen = d.autosave_gen.wrapping_add(1);
            if d.autosave_in_flight {
                d.pending_draft_sync = true;
                return;
            }
            d.autosave_in_flight = true;
            (d.opened.vault.clone(), d.snapshot(cx))
        };
        let task = cx.background_spawn(async move { vault.keep_editor(drafts) });
        cx.spawn(async move |owner, cx| {
            let res = task.await;
            let _ = owner.update(cx, |v, cx| {
                if v.workspace_key() != Some(expected_ws) {
                    return;
                }
                let need_resync = if let Some(d) = &mut v.desk {
                    d.autosave_in_flight = false;
                    if let Ok(saved) = res {
                        let has_any = saved.present();
                        *d.opened.drafts = saved;
                        d.autosave_own_revision = has_any;
                        if !has_any {
                            d.autosave_status = None;
                        }
                    }
                    std::mem::take(&mut d.pending_draft_sync)
                } else {
                    false
                };
                if need_resync {
                    v.sync_drafts_to_disk_quiet(cx);
                }
                cx.notify();
            });
        })
        .detach();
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
                        .child(Button::new("keep-backup").small().label("取消").on_click({
                            let o_cancel = owner.clone();
                            move |_, w, cx| {
                                w.close_dialog(cx);
                                if close {
                                    let _ = o_cancel.update(cx, |v, cx| {
                                        v.notify_window_close_cancelled(cx);
                                    });
                                }
                            }
                        }))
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
        if self.busy() {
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
            let mut multi_originals = BTreeMap::new();
            for (key, m) in &drafts.multi_markdown {
                if let Some((path, raw)) = &m.opened {
                    let page = Page::parse(
                        vault.workspace(),
                        vault.layout(),
                        path.clone(),
                        raw.clone().into(),
                    )
                    .map_err(io::Error::other)?;
                    if page.document.key.id != m.id || page.document.kind != m.kind {
                        return Err(io::Error::other(format!("草稿缓冲文档身份不符：{key}")));
                    }
                    multi_originals.insert(key.clone(), Arc::new(page));
                }
            }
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
            Ok(Response::Draft(Box::new(Reply::Resume(original, multi_originals, tree))).outcome())
        });
    }

    /// 根据 `MarkdownDraft` 构造带监听订阅与滚动位置的 `Editor`。
    fn hydrate_editor_from_draft(
        m: &MarkdownDraft,
        before: Option<Arc<Page>>,
        vault: &LocalVault,
        shelf: &Shelf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Editor {
        let conflict = before.as_ref().and_then(|p| {
            let now = shelf.library.find(&p.document.key);
            if now.is_some_and(|v| v.version == p.version) {
                return None;
            }
            Some(Conflict {
                opened: p.raw.clone(),
                disk: now.map(|v| v.raw.clone()),
                local: m.raw.clone().unwrap_or_default().into(),
            })
        });
        let is_script = m.mode == "script"
            || before
                .as_ref()
                .is_some_and(|p| p.document.format.is_script());
        let mode = if is_script {
            EditorMode::Script
        } else {
            EditorMode::Markdown
        };
        let view_mode = match m.view_mode.as_str() {
            "source" => DocViewMode::Source,
            "reading" => DocViewMode::Reading,
            _ if is_script => DocViewMode::Source,
            _ => DocViewMode::Split,
        };
        let opened_stamp = before
            .as_ref()
            .and_then(|p| vault.check_file_stamp(&p.path).ok());
        let tags_default = if !m.tags.is_empty() {
            m.tags.join(", ")
        } else {
            before
                .as_ref()
                .map(|p| p.document.tags.join(", "))
                .unwrap_or_default()
        };
        let body_default = m.body.clone();
        let raw_default = m.raw.clone().unwrap_or_default();
        let draft_key = before
            .as_ref()
            .map(|p| p.document.key.id.clone())
            .unwrap_or_else(|| format!("@new:{}", m.id));
        let body = cx.new(|cx| {
            EditorState::new(w, cx)
                .line_number(true)
                .soft_wrap(true)
                .searchable(true)
                .default_value(body_default)
        });
        if m.scroll_y > 0 {
            body.update(cx, |s, cx| {
                s.set_scroll_offset(point(px(0.), px(m.scroll_y as f32)), cx)
            });
        }
        let raw = cx.new(|cx| {
            EditorState::new(w, cx)
                .line_number(true)
                .soft_wrap(false)
                .searchable(true)
                .default_value(raw_default)
        });
        let body_watch = Self::subscribe_editor_body(&body, cx);
        let raw_watch = Self::subscribe_editor_raw(&raw, cx);
        let filename = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("文件名")
                .default_value(m.filename.clone())
        });
        let extension = cx.new(|cx| {
            InputState::new(w, cx).default_value(if m.extension.is_empty() {
                if is_script { "sql".into() } else { "md".into() }
            } else {
                m.extension.clone()
            })
        });
        let id = cx.new(|cx| InputState::new(w, cx).default_value(m.id.clone()));
        let title = cx.new(|cx| InputState::new(w, cx).default_value(m.title.clone()));
        let slug = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("可选简短需求概述（留空按标题推导）")
                .default_value(m.slug.clone())
        });
        let tags = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("逗号分隔，写入文档 Frontmatter tags")
                .default_value(tags_default)
        });
        let meta_watches =
            Self::subscribe_editor_meta(&[&filename, &extension, &id, &title, &slug, &tags], cx);
        Editor {
            draft_key,
            mode,
            view_mode,
            before,
            kind: m.kind,
            target_dir: m.target_dir.clone(),
            owner_req: m.owner_req.clone(),
            filename,
            extension,
            yaml: m.yaml || is_script,
            conflict,
            disk_changed: false,
            opened_stamp,
            dirty: true,
            id,
            title,
            slug,
            tags,
            body,
            raw,
            wiki_suggest: None,
            split_preview_doc: None,
            _preview_task: None,
            _body_watch: body_watch,
            _raw_watch: raw_watch,
            _meta_watches: meta_watches,
        }
    }

    /// 草稿保留到显式删除，恢复不会消费唯一备份。
    pub(super) fn show_draft(&mut self, reply: Reply, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.desk else { return };
        match reply {
            Reply::Stored(saved, close) => {
                d.autosave_gen = d.autosave_gen.wrapping_add(1);
                d.pending_draft_sync = false;
                let changed = saved.present()
                    && d.snapshot(cx)
                        != (Drafts {
                            revision: d.opened.drafts.revision,
                            ..(*saved).clone()
                        });
                d.opened.drafts = saved;
                if changed {
                    self.error = Some("暂存期间编辑已变化，已保留窗口，请重新暂存".into());
                    if close {
                        self.notify_window_close_cancelled(cx);
                    }
                } else {
                    d.editor = None;
                    d.draft_buffers.clear();
                    d.code = None;
                    d.autosave_task = None;
                    d.autosave_status = None;
                    if close {
                        self.finish_saved_close(true, w, cx);
                    } else {
                        self.refresh_documents(true, false, w, cx)
                    }
                }
            }
            Reply::Resume(before, mut multi_originals, tree) => {
                let vault = d.opened.vault.clone();
                let shelf = d.opened.shelf.clone();
                let primary_draft = d.opened.drafts.markdown.clone();
                let multi = d.opened.drafts.multi_markdown.clone();
                d.autosave_own_revision = true;
                for (key, m) in multi {
                    let b = multi_originals.remove(&key);
                    let ed = Self::hydrate_editor_from_draft(&m, b, &vault, &shelf, w, cx);
                    if let Some(d) = &mut self.desk {
                        d.draft_buffers.insert(key, ed);
                    }
                }
                if let Some(m) = primary_draft {
                    let ed = Self::hydrate_editor_from_draft(&m, before, &vault, &shelf, w, cx);
                    if let Some(d) = &mut self.desk {
                        d.selected = Some(m.id.clone());
                        d.editor = Some(ed);
                        if let Some(e) = &d.editor
                            && e.conflict.is_some()
                            && let Ok(text) = e.local(d, cx)
                            && let Some(c) = d.editor.as_mut().and_then(|e| e.conflict.as_mut())
                        {
                            c.local = text.into();
                        }
                        d.schedule_split_preview(cx);
                    }
                }
                if let Some(d) = &mut self.desk
                    && let (Some(t), Some(s)) = (tree, &d.opened.drafts.source)
                {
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
        for (k, m) in &d.opened.drafts.multi_markdown {
            text.push_str(&format!(
                "\n--- 草稿缓冲 {k} ---\n{}\n{}\n",
                m.title, m.body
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
        let Some(d) = &self.desk else {
            return shell::toolbar(cx);
        };
        let bar = shell::toolbar(cx);
        if d.editor.is_some() || !d.draft_buffers.is_empty() {
            let status_txt = d
                .autosave_status
                .as_deref()
                .unwrap_or("草稿独立保存，不覆盖原文件");
            let buf_count =
                d.draft_buffers.len() + usize::from(d.editor.as_ref().is_some_and(|e| e.dirty));
            // 为被暂存的未保存新建草稿（`@new:*`）及缓冲草稿提供可点击恢复入口，防止不可达。
            let stashed_new: Vec<(String, String)> = d
                .draft_buffers
                .iter()
                .filter(|(k, _)| k.starts_with("@new:"))
                .map(|(k, ed)| {
                    let t = ed.title.read(cx).value().trim().to_owned();
                    let label = if t.is_empty() {
                        k.trim_start_matches("@new:").to_owned()
                    } else {
                        t
                    };
                    (k.clone(), label)
                })
                .collect();
            let mut row = bar.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(if buf_count > 1 {
                        format!("{buf_count} 份未保存草稿 · {status_txt}")
                    } else {
                        status_txt.to_owned()
                    }),
            );
            for (idx, (dk, label)) in stashed_new.into_iter().take(2).enumerate() {
                row = row.child(
                    Button::new(("resume-new-draft", idx))
                        .xsmall()
                        .ghost()
                        .label(format!("续写 {label}"))
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.resume_stashed_draft(&dk, w, cx);
                        })),
                );
            }
            row.child(
                Button::new("save-backup")
                    .xsmall()
                    .outline()
                    .label("暂存")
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
