//! 文档工作台导航、编辑、粘贴、监控与视图模式处理器。

use super::*;

impl WorkspacePreview {
    /// 拦截关窗、后台覆盖与外置写盘等可能丢失草稿的入口（含全部后台草稿缓冲）。
    pub(in crate::preview) fn editing(&self) -> bool {
        self.desk
            .as_ref()
            .is_some_and(|d| d.editor.is_some() || !d.draft_buffers.is_empty() || d.code.is_some())
            || self.editing_work()
    }

    /// 仅判断当前是否存在正在打开的文档/源码编辑器（后台暂存草稿不阻断阅读与切页）。
    pub(in crate::preview) fn has_active_doc_editor(&self) -> bool {
        self.desk
            .as_ref()
            .is_some_and(|d| d.editor.is_some() || d.code.is_some())
    }

    /// 登记、策略预览和保存各自独占窗口；后台暂存草稿仍允许在工作区内切换视图。
    pub(in crate::preview) fn may_switch_view(&self) -> bool {
        self.session.profile.is_some()
            && self.selection.is_none()
            && self.policy.is_none()
            && !self.busy()
            && !self.has_active_doc_editor()
            && !self.editing_work()
    }

    /// 从其他视图跳转至「文档」页并定位到指定文档 ID（若存在该文档草稿缓冲则自动恢复）。
    pub(in crate::preview) fn open_document_by_id(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let (req_prefetch, restored_focus) = if let Some(desk) = &mut self.desk
            && desk.opened.shelf.library.pages.contains_key(&id)
        {
            desk.stash_active_editor();
            desk.highlight_slug = None;
            desk.push_history(&id);
            let target_page = desk.opened.shelf.library.pages.get(&id).cloned();
            if let Some(target_page) = &target_page {
                if !desk.doc_filter.matches(target_page) {
                    desk.doc_filter = DocFilter::All;
                }
                if !desk.matches_tags(target_page) {
                    desk.tag_filters.clear();
                }
            }
            desk.selected = Some(id.clone());
            let mut restored = None;
            if let Some(buf) = desk.draft_buffers.remove(&id) {
                restored = Some(if buf.mode == EditorMode::Script || buf.yaml {
                    buf.raw.read(cx).focus_handle(cx)
                } else {
                    buf.body.read(cx).focus_handle(cx)
                });
                desk.editor = Some(buf);
                desk.schedule_split_preview(cx);
            } else {
                desk.reset_body_scroll();
            }
            desk.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            desk.display(
                desk.opened.shelf.library.pages.keys().cloned().collect(),
                false,
                cx,
            );
            desk.unfold_ancestors(&id, cx);
            desk.warm_selected(cx.theme().is_dark());
            if let Some(pos) = desk.doc_row_index(&id) {
                desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            let pref = target_page.and_then(|p| desk.owner_req_dir(&p));
            self.set_active_view(PrimaryView::Documents, cx);
            if let Some(fh) = &restored {
                fh.focus(window, cx);
            } else {
                self.focus_if_active(window, cx);
            }
            cx.notify();
            (pref, restored.is_some())
        } else {
            self.pending_doc_id = Some(id);
            self.open_documents(window, cx);
            return;
        };
        let _ = restored_focus;
        self.ensure_selected_assets(window, cx);
        if let Some((rid, rdir)) = req_prefetch {
            self.ensure_req_artifacts(rid, rdir, window, cx);
        }
    }

    /// 统一处理 Markdown 正文里的双链与标准链接点击。
    pub(in crate::preview) fn follow_markdown_link(
        &mut self,
        link: MarkdownLink,
        from_id: Option<String>,
        in_work: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match link {
            MarkdownLink::Href(url)
                if url.starts_with("http://") || url.starts_with("https://") =>
            {
                cx.open_url(&url);
            }
            MarkdownLink::Href(url) if url.starts_with('#') => {
                let slug =
                    gitspace_domain::documents::normalize_heading_slug(url.trim_start_matches('#'));
                let dark = cx.theme().is_dark();
                if let Some(desk) = &mut self.desk {
                    desk.scroll_to_heading(&slug, dark);
                    self.error = None;
                }
                cx.notify();
            }
            MarkdownLink::Href(url) => {
                let (target, anchor) = url
                    .split_once('#')
                    .map_or((url.as_str(), None), |(t, a)| (t, Some(a)));
                self.jump_internal_target(target, anchor, from_id.as_deref(), in_work, window, cx);
            }
            MarkdownLink::Wiki { target, anchor } => {
                self.jump_internal_target(
                    &target,
                    anchor.as_deref(),
                    from_id.as_deref(),
                    in_work,
                    window,
                    cx,
                );
            }
        }
    }

    /// 解析内部链接并跳转至目标文档或需求；未命中时给出明确提示。
    pub(in crate::preview) fn jump_internal_target(
        &mut self,
        target: &str,
        anchor: Option<&str>,
        from_id: Option<&str>,
        in_work: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resolved = if in_work {
            self.board
                .as_ref()
                .and_then(|b| {
                    let lib = b.library();
                    let from_path = from_id
                        .and_then(|fid| lib.pages.get(fid))
                        .map(|p| p.path.as_path());
                    lib.resolve_link(from_path, target)
                })
                .map(|id| (id, true))
                .or_else(|| {
                    self.desk
                        .as_ref()
                        .and_then(|d| {
                            let lib = &d.opened.shelf.library;
                            let from_path = from_id
                                .and_then(|fid| lib.pages.get(fid))
                                .map(|p| p.path.as_path());
                            lib.resolve_link(from_path, target)
                        })
                        .map(|id| (id, false))
                })
        } else {
            self.desk
                .as_ref()
                .and_then(|d| {
                    let lib = &d.opened.shelf.library;
                    let from_path = from_id
                        .and_then(|fid| lib.pages.get(fid))
                        .map(|p| p.path.as_path());
                    lib.resolve_link(from_path, target)
                })
                .map(|id| (id, false))
        };
        let Some((id, is_work_req)) = resolved else {
            let suffix = anchor.map(|a| format!("#{a}")).unwrap_or_default();
            self.error = Some(format!("未找到引用目标：{target}{suffix}"));
            cx.notify();
            return;
        };
        self.error = None;
        if in_work
            && is_work_req
            && let Some(board) = &mut self.board
            && let Some(page) = board.library().pages.get(&id)
            && page.document.kind == Kind::Requirement
        {
            board.select_id(&id, cx);
            cx.notify();
            return;
        }
        if self.desk.is_none() {
            self.pending_doc_anchor = anchor.map(str::to_owned);
        }
        self.open_document_by_id(id, window, cx);
        if self.desk.is_some()
            && let Some(sec) = anchor
        {
            let slug = gitspace_domain::documents::normalize_heading_slug(sec);
            let dark = cx.theme().is_dark();
            if let Some(desk) = &mut self.desk {
                desk.scroll_to_heading(&slug, dark);
                cx.notify();
            }
        }
    }

    /// 切换指定目录（或 `@extra-root:<id>` 额外目录）的隐藏配置并立即同步刷新。
    pub(in crate::preview) fn toggle_hidden_dir(
        &mut self,
        rel_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || self.editing() {
            return;
        }
        let Some(desk) = &self.desk else { return };
        let Some(entry) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let entry_key = desk.opened.vault.workspace();
        let dir = rel_dir;
        self.run("更新目录显示规则", None, window, cx, move |db| {
            db.mutate_document_layout(entry_key, |layout| {
                if let Some(extra_id) = dir.strip_prefix("@extra-root:") {
                    if let Some(extra) = layout.extra_dirs.iter_mut().find(|e| e.id == extra_id) {
                        extra.visible = !extra.visible;
                    }
                } else if let Some(pos) = layout.hidden_dirs.iter().position(|d| d == &dir) {
                    layout.hidden_dirs.remove(pos);
                } else {
                    layout.hidden_dirs.push(dir);
                }
                Ok(())
            })?;
            match db.inspect_vault(&entry)? {
                VaultStatus::Ready(vault) => Response::open(vault),
                VaultStatus::Proposed(plan) => {
                    Ok(Response::Ask(plan, db.document_settings(entry_key)).outcome())
                }
            }
        });
    }

    /// 从需求工作台跳转至文档视图并直接打开会话子文档/脚本新建编辑器。
    pub(in crate::preview) fn open_new_session_doc_from_work(
        &mut self,
        mode: EditorMode,
        req_id: String,
        req_dir: PathBuf,
        ext_hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.desk.is_some() {
            self.set_active_view(PrimaryView::Documents, cx);
            self.start_new_file_editor(
                mode,
                Kind::Knowledge,
                Some(req_dir),
                Some(req_id),
                ext_hint,
                window,
                cx,
            );
            return;
        }
        self.pending_new_doc = Some((mode, req_id, req_dir, ext_hint));
        self.open_documents(window, cx);
    }

    /// 后退至上一篇阅读文档，不覆盖前进栈。
    pub(in crate::preview) fn go_back_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || self.has_active_doc_editor() {
            return;
        }
        let req_prefetch = {
            let Some(desk) = &mut self.desk else { return };
            let Some(prev) = desk.back_stack.pop() else {
                return;
            };
            if !desk.opened.shelf.library.pages.contains_key(&prev) {
                return;
            }
            if let Some(cur) = desk.selected.clone()
                && cur != prev
            {
                desk.forward_stack.push(cur);
            }
            Self::focus_desk_doc(desk, &prev, window, cx);
            desk.page().and_then(|p| desk.owner_req_dir(p))
        };
        self.ensure_selected_assets(window, cx);
        if let Some((rid, rdir)) = req_prefetch {
            self.ensure_req_artifacts(rid, rdir, window, cx);
        }
        self.focus_if_active(window, cx);
        cx.notify();
    }

    /// 前进至下一篇阅读文档，不覆盖后退栈。
    pub(in crate::preview) fn go_forward_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || self.has_active_doc_editor() {
            return;
        }
        let req_prefetch = {
            let Some(desk) = &mut self.desk else { return };
            let Some(next) = desk.forward_stack.pop() else {
                return;
            };
            if !desk.opened.shelf.library.pages.contains_key(&next) {
                return;
            }
            if let Some(cur) = desk.selected.clone()
                && cur != next
            {
                desk.back_stack.push(cur);
            }
            Self::focus_desk_doc(desk, &next, window, cx);
            desk.page().and_then(|p| desk.owner_req_dir(p))
        };
        self.ensure_selected_assets(window, cx);
        if let Some((rid, rdir)) = req_prefetch {
            self.ensure_req_artifacts(rid, rdir, window, cx);
        }
        self.focus_if_active(window, cx);
        cx.notify();
    }

    /// 在不修改历史栈的前提下定位并高亮指定文档。
    pub(in crate::preview) fn focus_desk_doc(
        desk: &mut Desk,
        id: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(target_page) = desk.opened.shelf.library.pages.get(id)
            && !desk.doc_filter.matches(target_page)
        {
            desk.doc_filter = DocFilter::All;
        }
        desk.highlight_slug = None;
        desk.selected = Some(id.to_owned());
        desk.reset_body_scroll();
        if !desk.visible.iter().any(|s| s == id) {
            desk.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            desk.display(
                desk.opened.shelf.library.pages.keys().cloned().collect(),
                false,
                cx,
            );
        }
        desk.unfold_ancestors(id, cx);
        desk.warm_selected(cx.theme().is_dark());
        if let Some(pos) = desk.doc_row_index(id) {
            desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
        }
    }

    /// 进入时只读检查本区绑定。首次使用必须经过专门的确认按钮。
    pub(in crate::preview) fn open_documents(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_switch_view() || window.has_active_dialog(cx) {
            return;
        }
        if let Some(profile) = &self.session.profile {
            let entry = profile.workspace.clone();
            self.watch.in_flight_doc_seq = self.watch.received("documents");
            let prev_shelf = self
                .cached_shelf
                .as_ref()
                .filter(|(k, _)| *k == entry.key)
                .map(|(_, s)| s.clone());
            self.run_read(
                Lane::Documents,
                "核对文档根",
                Some(entry.key.0.to_string()),
                window,
                cx,
                move |db, cancel| match db.inspect_vault(&entry)? {
                    VaultStatus::Proposed(plan) => {
                        Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                    }
                    VaultStatus::Ready(vault) => {
                        Response::open_cancellable(vault, prev_shelf.as_deref(), &cancel)
                    }
                },
            );
        }
    }

    /// 只向用户展示已核对的新路径、布局与配置入口，回车不能确认写入。
    pub(in crate::preview) fn ask_vault(
        &self,
        plan: VaultPlan,
        settings: PathBuf,
        new_work: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = settings;
        let root = plan.path().display().to_string();
        let overrides = plan.overrides().join("、");
        let source = if overrides.is_empty() {
            "采用内置预设".to_owned()
        } else {
            format!("本区覆盖{overrides}，其余沿用内置预设")
        };
        let layout = plan.layout();
        let names = format!(
            "{} / {}   ·   {}",
            layout.requirements, layout.primary, layout.knowledge
        );
        let mapping = layout
            .fields
            .iter()
            .map(|(k, v)| format!("{k} → {v}"))
            .collect::<Vec<_>>()
            .join("，");
        let plan = Rc::new(RefCell::new(Some(plan)));
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let plan = plan.clone();
            let owner = owner.clone();
            let cancel = Button::new("vault-back")
                .small()
                .label("取消")
                .on_click(|_, window, cx| window.close_dialog(cx));
            let confirm = Button::new("vault-enable")
                .small()
                .primary()
                .label("确认创建")
                .on_click(move |_, window, cx| {
                    let Some(plan) = plan.borrow_mut().take() else {
                        return;
                    };
                    window.close_dialog(cx);
                    let _ = owner.update(cx, |view, cx| {
                        if view.ticket == ticket && view.may_switch_view() {
                            view.run("启用本区文档", None, window, cx, move |db| {
                                let vault = db.enable_vault(plan)?;
                                if new_work {
                                    work::load(vault, true)
                                } else {
                                    Response::open(vault)
                                }
                            });
                        }
                    });
                });
            dialog
                .width(px(540.))
                .title("初始化文档库")
                .description(format!("{source}，将创建空文档库与本地索引。"))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_kv_card(
                            &[
                                ("文档库位置", root.clone()),
                                ("目录结构", names.clone()),
                                (
                                    "属性映射",
                                    if mapping.is_empty() {
                                        "内置默认".into()
                                    } else {
                                        mapping.clone()
                                    },
                                ),
                            ],
                            true,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "如需自定义路径或目录名，请先前往「设置 → 文档与知识库」。",
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .footer(DialogFooter::new().child(cancel).child(confirm))
        });
    }

    /// 订阅正文 `EditorState` 变更事件：标记脏状态、同步 `[[` 补全、防抖预览与 2s 自动暂存。
    pub(in crate::preview) fn subscribe_editor_body(
        body: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(body, |view, _src, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(desk) = &mut view.desk
            {
                if let Some(ed) = &mut desk.editor {
                    ed.dirty = true;
                }
                desk.update_wiki_autocomplete(cx);
                desk.sync_split_scroll(cx);
                desk.schedule_split_preview(cx);
                desk.schedule_autosave(cx);
                cx.notify();
            }
        })
    }

    /// 订阅源码 `EditorState` 变更事件：标记脏状态并安排 2s 自动暂存。
    pub(in crate::preview) fn subscribe_editor_raw(
        raw: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(raw, |view, _src, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(desk) = &mut view.desk
            {
                if let Some(ed) = &mut desk.editor {
                    ed.dirty = true;
                }
                desk.schedule_autosave(cx);
                cx.notify();
            }
        })
    }

    /// 订阅编辑器元数据输入框变更事件：标记脏状态并触发 2s 自动暂存。
    pub(in crate::preview) fn subscribe_editor_meta(
        inputs: &[&Entity<InputState>],
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        inputs
            .iter()
            .map(|inp| {
                cx.subscribe(*inp, |view, _src, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(desk) = &mut view.desk
                    {
                        if let Some(ed) = &mut desk.editor {
                            ed.dirty = true;
                        }
                        desk.schedule_autosave(cx);
                        cx.notify();
                    }
                })
            })
            .collect()
    }

    /// 从后台暂存缓冲恢复指定文档或新建草稿（`@new:*`）并切换为当前激活编辑器。
    pub(in crate::preview) fn resume_stashed_draft(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        let Some(buf) = desk.draft_buffers.remove(key) else {
            return;
        };
        desk.stash_active_editor();
        if let Some(before) = &buf.before {
            let id = before.document.key.id.clone();
            desk.selected = Some(id.clone());
            desk.unfold_ancestors(&id, cx);
            if let Some(pos) = desk.doc_row_index(&id) {
                desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
        }
        let focus = if buf.mode == EditorMode::Script || buf.yaml {
            buf.raw.read(cx).focus_handle(cx)
        } else if buf.before.is_none() {
            buf.title.read(cx).focus_handle(cx)
        } else {
            buf.body.read(cx).focus_handle(cx)
        };
        desk.editor = Some(buf);
        desk.schedule_split_preview(cx);
        focus.focus(w, cx);
        self.error = None;
        cx.notify();
    }

    /// 应用 `[[` 自动补全选中的候选项到当前正文编辑器。
    pub(in crate::preview) fn apply_wiki_completion(
        &mut self,
        item: &WikiSuggestItem,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &mut self.desk else { return };
        let Some(editor) = &mut desk.editor else {
            return;
        };
        let Some(suggest) = editor.wiki_suggest.take() else {
            return;
        };
        let text = editor.body.read(cx).value().to_string();
        let start = suggest.replace_start.min(text.len());
        let end = suggest.replace_end.min(text.len());
        if start <= end && text.is_char_boundary(start) && text.is_char_boundary(end) {
            let mut next = String::with_capacity(text.len() + item.insert_text.len() + 2);
            next.push_str(&text[..start]);
            next.push_str(&item.insert_text);
            let after = &text[end..];
            if !after.starts_with("]]") {
                next.push_str("]]");
            }
            next.push_str(after);
            editor.body.update(cx, |s, cx| {
                s.set_value(next, w, cx);
                s.focus_handle(cx).focus(w, cx);
            });
            editor.dirty = true;
            desk.schedule_split_preview(cx);
            desk.schedule_autosave(cx);
            cx.notify();
        }
    }

    /// 决策 3A：拦截编辑器粘贴图片/本地图片文件，后台安全落盘至 `assets/` 并插入相对 Markdown 引用。
    pub(in crate::preview) fn handle_editor_paste(
        &mut self,
        item: &ClipboardItem,
        is_raw_editor: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        enum PasteSource {
            Bytes(String, Vec<u8>),
            File(PathBuf, String),
        }
        let mut unsupported_image = false;
        let source: Option<PasteSource> = item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(img) => {
                let ext = match img.format {
                    ImageFormat::Png => "png",
                    ImageFormat::Jpeg => "jpg",
                    ImageFormat::Webp => "webp",
                    ImageFormat::Gif => "gif",
                    _ => {
                        unsupported_image = true;
                        return None;
                    }
                };
                Some(PasteSource::Bytes(
                    format!("paste.{ext}"),
                    img.bytes.clone(),
                ))
            }
            ClipboardEntry::ExternalPaths(paths) => {
                let p = paths.paths().first()?;
                let ext = p.extension()?.to_str()?.to_ascii_lowercase();
                if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
                    let name = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("image.png")
                        .to_owned();
                    Some(PasteSource::File(p.clone(), name))
                } else {
                    None
                }
            }
            _ => None,
        });
        if unsupported_image && source.is_none() {
            self.error = Some("暂不支持粘贴该图片格式，请使用 PNG/JPG/WebP/GIF".into());
            cx.notify();
            return true;
        }
        let Some(source) = source else {
            return false;
        };
        let Some(desk) = &self.desk else {
            return false;
        };
        let Some(editor) = &desk.editor else {
            return false;
        };
        let Some(before) = &editor.before else {
            self.error = Some("请先保存新建文档后再粘贴图片附件".into());
            cx.notify();
            return true;
        };
        if !before.document.write_policy.is_writable() {
            self.error = Some(before.document.write_policy.reason_text().into());
            cx.notify();
            return true;
        }
        let vault = desk.opened.vault.clone();
        let expected_ws = vault.workspace();
        let expected_draft_key = editor.draft_key.clone();
        let doc_path = before.path.clone();
        let target_state = if is_raw_editor {
            editor.raw.clone()
        } else {
            editor.body.clone()
        };
        let hint_name = match &source {
            PasteSource::Bytes(name, _) | PasteSource::File(_, name) => name.clone(),
        };
        let alt_text = hint_name
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_owned())
            .unwrap_or_else(|| "image".into());
        let task = cx.background_spawn(async move {
            const MAX_PASTE_BYTES: u64 = 16 * 1024 * 1024;
            match source {
                PasteSource::Bytes(name, bytes) => {
                    if bytes.len() as u64 > MAX_PASTE_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "图片超过 16 MiB 上限",
                        ));
                    }
                    vault.save_pasted_image(&doc_path, &name, &bytes)
                }
                PasteSource::File(path, name) => {
                    let meta = std::fs::symlink_metadata(&path)?;
                    if !meta.file_type().is_file() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "仅支持粘贴普通图片文件，已拒绝符号链接或特殊文件",
                        ));
                    }
                    if meta.len() > MAX_PASTE_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "图片超过 16 MiB 上限",
                        ));
                    }
                    let bytes = std::fs::read(&path)?;
                    if bytes.len() as u64 > MAX_PASTE_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "图片超过 16 MiB 上限",
                        ));
                    }
                    vault.save_pasted_image(&doc_path, &name, &bytes)
                }
            }
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) {
                        return;
                    }
                    if !v
                        .desk
                        .as_ref()
                        .and_then(|d| d.editor.as_ref())
                        .is_some_and(|e| e.draft_key == expected_draft_key)
                    {
                        return;
                    }
                    match res {
                        Ok((abs_path, rel_ref)) => {
                            let md_ref = {
                                let state_ref = target_state.read(cx);
                                let text = state_ref.value();
                                let cursor = state_ref.cursor().min(text.len());
                                let before_cursor = text.get(..cursor).unwrap_or("");
                                let need_leading_nl =
                                    !before_cursor.is_empty() && !before_cursor.ends_with("\n\n");
                                let prefix = if need_leading_nl {
                                    if before_cursor.ends_with('\n') {
                                        "\n"
                                    } else {
                                        "\n\n"
                                    }
                                } else {
                                    ""
                                };
                                let after_cursor = text.get(cursor..).unwrap_or("");
                                let suffix =
                                    if after_cursor.is_empty() || after_cursor.starts_with('\n') {
                                        "\n"
                                    } else {
                                        "\n\n"
                                    };
                                format!("{prefix}![{alt_text}]({rel_ref}){suffix}")
                            };
                            target_state.update(cx, |s, cx| s.insert(md_ref, w, cx));
                            v.receipt = Some(format!("已粘贴图片：{rel_ref}"));
                            v.error = None;
                            if let Some(d) = &mut v.desk {
                                let preview_path =
                                    crate::preview::image_support::prepare_display_image_path(
                                        &abs_path,
                                    );
                                d.selected_images.insert(rel_ref, preview_path);
                                if let Some(ed) = &mut d.editor {
                                    ed.dirty = true;
                                }
                                d.schedule_split_preview(cx);
                                d.schedule_autosave(cx);
                            }
                        }
                        Err(e) => {
                            v.error = Some(format!("粘贴图片失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        true
    }

    /// 异步预热当前选中文档的真实磁盘路径与 Markdown 本地图片映射（消除渲染线程 I/O）。
    pub(in crate::preview) fn ensure_selected_assets(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dark = cx.theme().is_dark();
        let (vault, desk_gen, meta_key, page, refs) = {
            let Some(desk) = &mut self.desk else { return };
            let Some(page) = desk.page().cloned() else {
                desk.selected_meta_key = None;
                desk.selected_disk_path = None;
                desk.selected_images.clear();
                desk.selected_image_preview = None;
                desk.selected_image_bytes = None;
                desk.selected_svg_source = None;
                desk.image_actual_size = false;
                desk.image_show_svg_source = false;
                return;
            };
            let meta_key = (page.document.key.id.clone(), page.version.0.clone());
            if desk.selected_meta_key.as_ref() == Some(&meta_key) {
                return;
            }
            desk.warm_selected(dark);
            let refs = if page.document.format.is_markdown() {
                desk.compiled_cache
                    .peek(&(page.document.key.id.clone(), page.version.0.clone(), dark))
                    .map(|c| c.image_refs())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            desk.selected_meta_key = Some(meta_key.clone());
            desk.selected_disk_path = None;
            desk.selected_images.clear();
            desk.selected_image_preview = None;
            desk.selected_image_bytes = None;
            desk.selected_svg_source = None;
            desk.image_actual_size = false;
            desk.image_show_svg_source = false;
            (
                desk.opened.vault.clone(),
                desk.desk_generation,
                meta_key,
                page,
                refs,
            )
        };
        let expected_ws = vault.workspace();
        let task = cx.background_spawn(async move {
            let disk_path = vault.disk_path(&page);
            let mut images = BTreeMap::new();
            for raw_rel in refs {
                if let Some(abs) = vault.resolve_local_image(&page.path, &raw_rel) {
                    let display = crate::preview::image_support::prepare_display_image_path(&abs);
                    images.insert(raw_rel, display);
                }
            }
            let (image_preview, image_bytes, svg_source) = if page.document.format.is_image() {
                let bytes = std::fs::symlink_metadata(&disk_path)
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|m| m.len());
                let preview = crate::preview::image_support::prepare_display_image_path(&disk_path);
                let src = if crate::preview::image_support::is_svg_path(&disk_path)
                    && bytes.is_some_and(|n| n <= 512 * 1024)
                {
                    std::fs::read_to_string(&disk_path).ok().map(Arc::from)
                } else {
                    None
                };
                (Some(preview), bytes, src)
            } else {
                (None, None, None)
            };
            (disk_path, images, image_preview, image_bytes, svg_source)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let (disk_path, images, image_preview, image_bytes, svg_source) = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) {
                        return;
                    }
                    if let Some(d) = &mut v.desk
                        && d.desk_generation == desk_gen
                        && d.selected_meta_key.as_ref() == Some(&meta_key)
                    {
                        d.selected_disk_path = Some(disk_path);
                        d.selected_images.extend(images);
                        d.selected_image_preview = image_preview;
                        d.selected_image_bytes = image_bytes;
                        d.selected_svg_source = svg_source;
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 异步预热需求目录附件元数据，杜绝在 `reader_panel()` 渲染路径同步读盘。
    pub(in crate::preview) fn ensure_req_artifacts(
        &mut self,
        req_id: String,
        req_rel_dir: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &mut self.desk else { return };
        if desk.req_artifacts.contains_key(&req_id) || desk.req_artifacts_loading.contains(&req_id)
        {
            return;
        }
        let expected_ws = desk.opened.vault.workspace();
        let desk_gen = desk.desk_generation;
        desk.req_artifacts_loading.insert(req_id.clone());
        let abs_dir = desk.opened.vault.root().join(req_rel_dir);
        let id_bg = req_id.clone();
        let task =
            cx.background_spawn(async move { inspect_requirement_dir_artifacts(&id_bg, &abs_dir) });
        cx.spawn_in(w, async move |owner, cx| {
            let artifacts = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) {
                        return;
                    }
                    if let Some(d) = &mut v.desk
                        && d.desk_generation == desk_gen
                    {
                        d.req_artifacts_loading.remove(&req_id);
                        d.req_artifacts.insert(req_id, artifacts);
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 切换当前文档的三态视图模式（`阅读 | 分屏 | 源码`），仅在切换成功后持久化偏好。
    pub(in crate::preview) fn switch_view_mode(
        &mut self,
        mode: DocViewMode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        // 新建未落盘文档优先处理，避免被当前选中旧文档的 `page()` 状态误导。
        let new_doc_state = self
            .desk
            .as_ref()
            .and_then(|d| d.editor.as_ref())
            .filter(|e| e.before.is_none())
            .map(|e| (e.mode, e.view_mode));
        if let Some((ed_mode, cur_view)) = new_doc_state {
            match mode {
                DocViewMode::Reading => {
                    if let Some(desk) = &mut self.desk {
                        desk.stash_active_editor();
                    }
                    self.ui_state.doc_view_mode = mode.as_str().into();
                    self.persist_ui_state(cx);
                    w.focus(&self.focus, cx);
                    cx.notify();
                }
                DocViewMode::Split => {
                    if ed_mode == EditorMode::Script {
                        self.error = Some("脚本文件仅支持源码编辑模式".into());
                        cx.notify();
                        return;
                    }
                    if let Some(desk) = &mut self.desk {
                        if let Some(ed) = &mut desk.editor
                            && cur_view != DocViewMode::Split
                        {
                            ed.view_mode = DocViewMode::Split;
                            ed.yaml = false;
                        }
                        desk.schedule_split_preview(cx);
                    }
                    self.ui_state.doc_view_mode = mode.as_str().into();
                    self.persist_ui_state(cx);
                    cx.notify();
                }
                DocViewMode::Source => {
                    if ed_mode == EditorMode::Markdown {
                        self.error = Some("新建文档请先保存后再切换 YAML 源码模式".into());
                        cx.notify();
                        return;
                    }
                    self.ui_state.doc_view_mode = mode.as_str().into();
                    self.persist_ui_state(cx);
                    cx.notify();
                }
            }
            return;
        }
        let Some(desk) = &self.desk else { return };
        let Some(page) = desk.page().cloned() else {
            return;
        };
        if !page.document.write_policy.is_writable() && mode == DocViewMode::Split {
            self.error = Some(page.document.write_policy.reason_text().into());
            cx.notify();
            return;
        }
        if page.document.format.is_image() && mode != DocViewMode::Reading {
            self.error = Some("图片文件仅支持只读预览".into());
            cx.notify();
            return;
        }
        if page.document.format.is_script() && mode == DocViewMode::Split {
            self.error = Some("脚本文件仅支持源码编辑模式".into());
            cx.notify();
            return;
        }
        match mode {
            DocViewMode::Reading => {
                if let Some(desk) = &mut self.desk {
                    desk.stash_active_editor();
                }
                self.ui_state.doc_view_mode = mode.as_str().into();
                self.persist_ui_state(cx);
                w.focus(&self.focus, cx);
                cx.notify();
            }
            DocViewMode::Split | DocViewMode::Source => {
                if !page.document.write_policy.is_writable() && mode == DocViewMode::Source {
                    Self::show_raw(page.path.display().to_string(), page.raw.clone(), w, cx);
                    return;
                }
                let same_doc = self
                    .desk
                    .as_ref()
                    .and_then(|d| d.editor.as_ref())
                    .and_then(|e| e.before.as_ref())
                    .is_some_and(|b| b.document.key == page.document.key);
                if same_doc {
                    let toggle_yaml = self
                        .desk
                        .as_ref()
                        .and_then(|d| d.editor.as_ref())
                        .is_some_and(|ed| {
                            ed.view_mode != mode
                                && ((mode == DocViewMode::Source && !ed.yaml)
                                    || (mode == DocViewMode::Split && ed.yaml))
                        });
                    if toggle_yaml {
                        if self.change_markup(false, w, cx) {
                            self.ui_state.doc_view_mode = mode.as_str().into();
                            self.persist_ui_state(cx);
                        }
                        return;
                    }
                    if let Some(desk) = &mut self.desk {
                        if let Some(ed) = &mut desk.editor {
                            ed.view_mode = mode;
                        }
                        desk.schedule_split_preview(cx);
                    }
                    self.ui_state.doc_view_mode = mode.as_str().into();
                    self.persist_ui_state(cx);
                    cx.notify();
                    return;
                }
                if self.start_editor_with_mode(None, mode, w, cx) {
                    self.ui_state.doc_view_mode = mode.as_str().into();
                    self.persist_ui_state(cx);
                }
            }
        }
    }

    /// 合并短时事件。编辑态每秒以 `FileStamp` 零全文读取检测外部修改；
    /// 当工作区锚点监听器未运行时兜底消费 `DocumentWatch` 队列，不再无条件 60s 全量重扫。
    pub(in crate::preview) fn monitor(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |owner, cx| {
            let mut last_stamp_check = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                type StampProbe = (PathBuf, FileStamp, String);
                let stamp_probes: Option<(LocalVault, Vec<StampProbe>)> = owner
                    .read_with(cx, |view, _| {
                        if !view.tab_active || !view.is_active_view(PrimaryView::Documents) {
                            return None;
                        }
                        if last_stamp_check.elapsed() < Duration::from_secs(1) {
                            return None;
                        }
                        let desk = view.desk.as_ref()?;
                        let mut probes = Vec::new();
                        let mut push_ed = |ed: &Editor| {
                            if let (Some(before), Some(opened_stamp)) =
                                (ed.before.as_ref(), ed.opened_stamp)
                                && !ed.disk_changed
                            {
                                probes.push((
                                    before.path.clone(),
                                    opened_stamp,
                                    ed.draft_key.clone(),
                                ));
                            }
                        };
                        if let Some(ed) = desk.editor.as_ref() {
                            push_ed(ed);
                        }
                        for ed in desk.draft_buffers.values() {
                            push_ed(ed);
                        }
                        if probes.is_empty() {
                            return None;
                        }
                        Some((desk.opened.vault.clone(), probes))
                    })
                    .ok()
                    .flatten();
                if let Some((vault, probes)) = stamp_probes {
                    last_stamp_check = Instant::now();
                    let expected_ws = vault.workspace();
                    let changed_keys = cx
                        .background_spawn(async move {
                            let mut dirty = Vec::new();
                            for (path, opened_stamp, draft_key) in probes {
                                let changed = vault
                                    .check_file_stamp(&path)
                                    .map(|now| now != opened_stamp)
                                    .unwrap_or(true);
                                if changed {
                                    dirty.push(draft_key);
                                }
                            }
                            dirty
                        })
                        .await;
                    if !changed_keys.is_empty() {
                        let _ = cx.update(|_, cx| {
                            let _ = owner.update(cx, |view, cx| {
                                if view.workspace_key() != Some(expected_ws) {
                                    return;
                                }
                                if let Some(desk) = &mut view.desk {
                                    let mut updated = false;
                                    if let Some(ed) = &mut desk.editor
                                        && changed_keys.contains(&ed.draft_key)
                                        && !ed.disk_changed
                                    {
                                        ed.disk_changed = true;
                                        updated = true;
                                    }
                                    for ed in desk.draft_buffers.values_mut() {
                                        if changed_keys.contains(&ed.draft_key) && !ed.disk_changed
                                        {
                                            ed.disk_changed = true;
                                            updated = true;
                                        }
                                    }
                                    if updated {
                                        cx.notify();
                                    }
                                }
                            });
                        });
                    }
                }
                let result = cx.update(|window, cx| {
                    owner.update(cx, |view, cx| {
                        if !view.is_active_view(PrimaryView::Documents) {
                            return;
                        }
                        let Some(desk) = &view.desk else { return };
                        if view.busy()
                            || view.has_active_doc_editor()
                            || window.has_active_dialog(cx)
                        {
                            return;
                        }
                        if view.watch.task.is_some() {
                            return;
                        }
                        let pending = desk.opened.watcher.as_ref().is_some_and(|w| w.pending());
                        if pending && desk.frozen.is_none() {
                            view.refresh_documents(false, false, window, cx);
                        }
                    })
                });
                if !matches!(result, Ok(Ok(()))) {
                    break;
                }
            }
        })
    }

    /// 保存和索引更新分开报告，索引不可用时仍能浏览已核验的原文。
    pub(in crate::preview) fn show_documents(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Code(reply) => self.show_code(*reply, window, cx),
            Response::Draft(reply) => self.show_draft(*reply, window, cx),
            Response::Archive(plan) => self.confirm_archive(*plan, window, cx),
            Response::Ask(plan, settings) => self.ask_vault(plan, settings, false, window, cx),
            Response::Open(opened) => {
                let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索本区全文"));
                let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
                    if let Some(desk) = &mut view.desk
                        && desk.search == source
                        && matches!(event, InputEvent::Change)
                    {
                        desk.filter(cx);
                    }
                });
                let panes = cx.new(|_| ResizableState::default());
                let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                let mut desk = Desk {
                    code: None,
                    opened,
                    search,
                    doc_filter: DocFilter::All,
                    tag_filters: BTreeSet::new(),
                    tag_match_all: false,
                    available_tags: vec![],
                    show_hidden: false,
                    visible: vec![],
                    search_hits: vec![],
                    grouping: DocTreeGrouping::from_str(&self.ui_state.doc_tree_grouping),
                    right_tab: DocRightTab::from_str(&self.ui_state.doc_right_tab),
                    sidebar_visible: self.ui_state.doc_sidebar_visible.unwrap_or(true),
                    graph_hops: 1,
                    health_scope_all: false,
                    folded: self.ui_state.doc_folded_dirs.iter().cloned().collect(),
                    tree_rows: vec![],
                    selected: None,
                    back_stack: vec![],
                    forward_stack: vec![],
                    scroll: UniformListScrollHandle::new(),
                    body_scroll: ScrollHandle::new(),
                    body_list_state: std::cell::RefCell::new((
                        String::new(),
                        String::new(),
                        0,
                        gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, px(240.)),
                    )),
                    preview_scroll: ScrollHandle::new(),
                    script_scroll: UniformListScrollHandle::new(),
                    properties_expanded: false,
                    session_strip_expanded: false,
                    toggled_callouts: BTreeSet::new(),
                    highlight_slug: None,
                    compiled_cache: DocLru::new(16, 16 * 1024 * 1024),
                    active_compiled: None,
                    script_lines_cache: DocLru::new(8, 8 * 1024 * 1024),
                    active_script_lines: None,
                    broken_link_candidates: std::cell::RefCell::new((0, false, BTreeMap::new())),
                    local_graph_cache: std::cell::RefCell::new(None),
                    req_artifacts: BTreeMap::new(),
                    req_artifacts_loading: BTreeSet::new(),
                    draft_buffers: BTreeMap::new(),
                    autosave_task: None,
                    autosave_status: None,
                    autosave_enabled: self.app_prefs.documents.autosave_enabled,
                    autosave_delay_secs: self.app_prefs.documents.autosave_delay_secs,
                    autosave_in_flight: false,
                    autosave_own_revision: false,
                    autosave_gen: 0,
                    pending_draft_sync: false,
                    last_dark: Some(cx.theme().is_dark()),
                    selected_images: BTreeMap::new(),
                    selected_disk_path: None,
                    selected_meta_key: None,
                    selected_image_preview: None,
                    selected_image_bytes: None,
                    selected_svg_source: None,
                    image_actual_size: false,
                    image_show_svg_source: false,
                    desk_generation: 1,
                    last_synced_line: 0,
                    panes,
                    list_focus: cx.focus_handle(),
                    _sizing: sizing,
                    fallback: false,
                    frozen: None,
                    editor: None,
                    _events: events,
                    _timer: Self::monitor(window, cx),
                    query: None,
                };
                desk.filter(cx);
                self.watch.last_doc_watch_seq =
                    desk.opened.watcher.as_ref().map_or(0, |w| w.event_seq());
                let open_seq = std::mem::take(&mut self.watch.in_flight_doc_seq);
                self.shelf_seq = self.shelf_seq.wrapping_add(1);
                self.desk_shelf_seq = self.shelf_seq;
                self.cached_shelf =
                    Some((desk.opened.vault.workspace(), desk.opened.shelf.clone()));
                if open_seq > 0 {
                    self.watch.mark_applied_up_to("documents", open_seq);
                }
                if let Some(target_id) = self.pending_doc_id.take()
                    && desk.opened.shelf.library.pages.contains_key(&target_id)
                {
                    desk.selected = Some(target_id.clone());
                    desk.unfold_ancestors(&target_id, cx);
                    if let Some(pos) = desk.doc_row_index(&target_id) {
                        desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                    }
                }
                desk.warm_selected(cx.theme().is_dark());
                let pending_anchor = self.pending_doc_anchor.take();
                if let Some(sec) = pending_anchor {
                    let slug = gitspace_domain::documents::normalize_heading_slug(&sec);
                    desk.scroll_to_heading(&slug, cx.theme().is_dark());
                }
                let initial_req = desk.page().and_then(|p| desk.owner_req_dir(p));
                self.desk = Some(desk);
                self.rebind_anchor_watcher_if_docs_changed(window, cx);
                self.set_active_view(PrimaryView::Documents, cx);
                self.ensure_selected_assets(window, cx);
                if let Some((rid, rdir)) = initial_req {
                    self.ensure_req_artifacts(rid, rdir, window, cx);
                }
                if let Some((mode, req_id, req_dir, ext_hint)) = self.pending_new_doc.take() {
                    self.start_new_file_editor(
                        mode,
                        Kind::Knowledge,
                        Some(req_dir),
                        Some(req_id),
                        ext_hint,
                        window,
                        cx,
                    );
                } else {
                    self.focus_if_active(window, cx);
                }
            }
            Response::Updated(result, saved) => {
                let had_saved = saved.is_some();
                if had_saved {
                    self.watch.note_self_doc_write();
                }
                let (req_prefetch, stats_ctx) = {
                    let Some(desk) = &mut self.desk else { return };
                    if let Some(id) = saved {
                        desk.draft_buffers.remove(&id);
                        desk.draft_buffers.remove(&format!("@new:{id}"));
                        let should_clear_editor = desk.editor.as_ref().is_some_and(|e| {
                            e.before.is_none()
                                || e.before.as_ref().is_some_and(|b| b.document.key.id == id)
                                || e.draft_key == id
                        });
                        if should_clear_editor {
                            desk.editor = None;
                        }
                        desk.selected = Some(id);
                        if desk.draft_buffers.is_empty() && desk.editor.is_none() {
                            desk.autosave_task = None;
                            desk.autosave_status = None;
                        }
                        desk.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        if should_clear_editor {
                            window.focus(&self.focus, cx);
                        }
                    }
                    let mut req_prefetch = None;
                    let mut stats_ctx = None;
                    match result {
                        Ok(shelf) => {
                            let doc_count = shelf.library.pages.len();
                            let req_count = shelf
                                .library
                                .pages
                                .values()
                                .filter(|p| p.document.kind == Kind::Requirement)
                                .count();
                            let old_selected = desk.selected.clone();
                            let old_selected_ver = old_selected
                                .as_ref()
                                .and_then(|id| desk.opened.shelf.library.pages.get(id))
                                .map(|p| p.version.0.clone());
                            let new_selected_ver = old_selected
                                .as_ref()
                                .and_then(|id| shelf.library.pages.get(id))
                                .map(|p| p.version.0.clone());
                            desk.opened.shelf = shelf.clone();
                            self.shelf_seq = self.shelf_seq.wrapping_add(1);
                            self.desk_shelf_seq = self.shelf_seq;
                            self.cached_shelf = Some((desk.opened.vault.workspace(), shelf));
                            if !had_saved {
                                let seq = std::mem::take(&mut self.watch.in_flight_doc_seq);
                                if seq > 0 {
                                    self.watch.mark_applied_up_to("documents", seq);
                                }
                            }
                            let selected_changed = had_saved
                                || desk.selected != old_selected
                                || new_selected_ver != old_selected_ver;
                            let current_req_id = desk
                                .page()
                                .filter(|p| p.document.kind == Kind::Requirement)
                                .map(|p| p.document.key.id.clone());
                            desk.req_artifacts.retain(|rid, _| {
                                desk.opened.shelf.library.pages.contains_key(rid)
                                    && !(selected_changed
                                        && current_req_id.as_deref() == Some(rid.as_str()))
                            });
                            desk.req_artifacts_loading.retain(|rid| {
                                desk.opened.shelf.library.pages.contains_key(rid)
                                    && !(selected_changed
                                        && current_req_id.as_deref() == Some(rid.as_str()))
                            });
                            desk.compiled_cache.retain(|(id, ver, _)| {
                                desk.opened
                                    .shelf
                                    .library
                                    .pages
                                    .get(id)
                                    .is_some_and(|p| p.version.0 == *ver)
                            });
                            desk.script_lines_cache.retain(|(id, ver, _)| {
                                desk.opened
                                    .shelf
                                    .library
                                    .pages
                                    .get(id)
                                    .is_some_and(|p| p.version.0 == *ver)
                            });
                            if selected_changed {
                                desk.selected_meta_key = None;
                                desk.selected_disk_path = None;
                                desk.selected_images.clear();
                            }
                            desk.desk_generation = desk.desk_generation.wrapping_add(1);
                            if let Some(code) = &mut desk.code
                                && let Some(page) = desk
                                    .opened
                                    .shelf
                                    .library
                                    .find(&code.scope.page.document.key)
                            {
                                code.scope.page = page.clone();
                            }
                            desk.frozen = None;
                            desk.filter(cx);
                            if let Some(id) = desk.selected.clone() {
                                desk.unfold_ancestors(&id, cx);
                                if let Some(row) = desk.doc_row_index(&id) {
                                    desk.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                                }
                            }
                            desk.warm_selected(cx.theme().is_dark());
                            req_prefetch = desk.page().and_then(|p| desk.owner_req_dir(p));
                            self.runtime.publish(runtime::DomainEvent::DocVaultUpdated {
                                doc_count,
                                req_count,
                            });
                            if self.settings.is_some() {
                                stats_ctx = Some(desk.opened.vault.clone());
                            }
                        }
                        Err(error) => {
                            desk.frozen = Some(error.to_string());
                            if !had_saved {
                                self.watch.in_flight_doc_seq = 0;
                                self.watch.record_retry_failure("documents");
                            }
                        }
                    }
                    (req_prefetch, stats_ctx)
                };
                if let Some(vault) = stats_ctx {
                    let expected_ws = vault.workspace();
                    let stats_task = cx.background_spawn(async move { vault.index_stats() });
                    cx.spawn(async move |owner, cx| {
                        let stats = stats_task.await;
                        let _ = owner.update(cx, |v, cx| {
                            if v.workspace_key() != Some(expected_ws) {
                                return;
                            }
                            v.set_doc_index_stats(stats, cx);
                        });
                    })
                    .detach();
                }
                self.ensure_selected_assets(window, cx);
                if let Some((rid, rdir)) = req_prefetch {
                    self.ensure_req_artifacts(rid, rdir, window, cx);
                }
                if had_saved {
                    self.sync_drafts_to_disk_quiet(cx);
                    self.flush_pending_refreshes(window, cx);
                }
            }
            Response::Conflict(conflict) => {
                if let Some(editor) = self.desk.as_mut().and_then(|d| d.editor.as_mut()) {
                    editor.conflict = Some(conflict.clone());
                    editor.disk_changed = true;
                }
                self.show_conflict_resolver(conflict, window, cx);
            }
            Response::Original(name, raw) => Self::show_raw(name, raw, window, cx),
        }
    }

    /// 设置页保存文档库配置后原地热重载 `Desk`，绝不切离当前设置视图。
    pub(in crate::preview) fn hot_reload_desk_vault(
        &mut self,
        vault: LocalVault,
        watcher: Option<Arc<DocumentWatch>>,
        warning: Option<String>,
        shelf: Arc<Shelf>,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &mut self.desk else { return };
        let doc_count = shelf.library.pages.len();
        let req_count = shelf
            .library
            .pages
            .values()
            .filter(|p| p.document.kind == Kind::Requirement)
            .count();
        desk.opened.vault = vault;
        desk.opened.watcher = watcher;
        desk.opened.warning = warning;
        desk.opened.shelf = shelf.clone();
        self.shelf_seq = self.shelf_seq.wrapping_add(1);
        self.desk_shelf_seq = self.shelf_seq;
        self.cached_shelf = Some((desk.opened.vault.workspace(), shelf.clone()));
        self.watch.watched_docs_root = None;
        self.watch.last_doc_watch_seq = desk.opened.watcher.as_ref().map_or(0, |w| w.event_seq());
        desk.req_artifacts.clear();
        desk.req_artifacts_loading.clear();
        desk.compiled_cache.clear();
        desk.script_lines_cache.clear();
        desk.selected_meta_key = None;
        desk.selected_disk_path = None;
        desk.selected_images.clear();
        desk.desk_generation = desk.desk_generation.wrapping_add(1);
        desk.frozen = None;
        if let Some(ed) = &mut desk.editor {
            ed.disk_changed = true;
        }
        if let Some(code) = &mut desk.code
            && let Some(page) = shelf.library.find(&code.scope.page.document.key)
        {
            code.scope.page = page.clone();
        }
        desk.filter(cx);
        if let Some(id) = desk.selected.clone() {
            desk.unfold_ancestors(&id, cx);
            if let Some(row) = desk.doc_row_index(&id) {
                desk.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            }
        }
        desk.warm_selected(cx.theme().is_dark());
        self.runtime.publish(runtime::DomainEvent::DocVaultUpdated {
            doc_count,
            req_count,
        });
    }

    /// 使用同一读取入口处理手动刷新、外部事件、定期复核和强制重建。
    pub(in crate::preview) fn refresh_documents(
        &mut self,
        full: bool,
        rebuild: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &self.desk else { return };
        if self.has_active_doc_editor() {
            return;
        }
        let vault = desk.opened.vault.clone();
        let watch = desk.opened.watcher.clone();
        let shelf = desk.opened.shelf.clone();
        let message = if rebuild {
            "重建索引"
        } else {
            "核对文档"
        };
        let dedup = Some(format!("{full}:{rebuild}"));
        self.watch.in_flight_doc_seq = self.watch.received("documents");
        self.run_read(
            Lane::Documents,
            message,
            dedup,
            window,
            cx,
            move |_, cancel| {
                let result = match watch {
                    Some(watch) if !rebuild => watch.refresh_cancellable(&shelf, full, &cancel),
                    _ => vault.refresh_cancellable(Some(&shelf), rebuild, &cancel),
                };
                Ok(Response::Updated(result.map(Arc::new), None).outcome())
            },
        );
    }

    /// 新建或编辑需求/知识 Markdown 文档（新建文档强制分屏以保留表单；已有文档沿用偏好）。
    pub(in crate::preview) fn start_editor(
        &mut self,
        new: Option<Kind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pref = DocViewMode::from_str(&self.ui_state.doc_view_mode);
        let target = if new.is_none() && pref == DocViewMode::Source {
            DocViewMode::Source
        } else {
            DocViewMode::Split
        };
        self.start_editor_with_mode(new, target, window, cx);
    }

    /// 以指定三态模式新建或编辑文档（自动检查 `WritePolicy` 并捕获初始 `FileStamp`）。
    /// 返回是否真正打开或恢复了编辑器（用于决定是否持久化视图模式）。
    pub(in crate::preview) fn start_editor_with_mode(
        &mut self,
        new: Option<Kind>,
        desired_mode: DocViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy()
            || self
                .desk
                .as_ref()
                .is_some_and(|d| d.code.is_some() && new.is_some())
        {
            return false;
        }
        let restore_switch = {
            let Some(desk) = &mut self.desk else {
                return false;
            };
            if desk.frozen.is_some() {
                return false;
            }
            if new.is_none()
                && let Some(cur_id) = desk.selected.clone()
                && let Some(buf) = desk.draft_buffers.remove(&cur_id)
            {
                desk.stash_active_editor();
                let need_toggle_yaml = buf.mode == EditorMode::Markdown
                    && matches!(desired_mode, DocViewMode::Split | DocViewMode::Source)
                    && buf.yaml != (desired_mode == DocViewMode::Source);
                let focus_fh = if buf.mode == EditorMode::Script || buf.yaml {
                    buf.raw.read(cx).focus_handle(cx)
                } else {
                    buf.body.read(cx).focus_handle(cx)
                };
                desk.editor = Some(buf);
                Some((need_toggle_yaml, focus_fh))
            } else {
                None
            }
        };
        if let Some((need_toggle_yaml, focus_fh)) = restore_switch {
            if need_toggle_yaml {
                if !self.change_markup(false, window, cx) {
                    if let Some(desk) = &mut self.desk {
                        desk.schedule_split_preview(cx);
                    }
                    self.error =
                        Some("已恢复本地草稿，但未能切换 YAML/表单视图，请先修正语法".into());
                    cx.notify();
                    return false;
                }
            } else if let Some(desk) = &mut self.desk {
                if let Some(ed) = &mut desk.editor
                    && ed.mode == EditorMode::Markdown
                    && matches!(desired_mode, DocViewMode::Split | DocViewMode::Source)
                {
                    ed.view_mode = desired_mode;
                }
                desk.schedule_split_preview(cx);
            }
            focus_fh.focus(window, cx);
            self.error = None;
            cx.notify();
            return true;
        }
        let Some(desk) = &mut self.desk else {
            return false;
        };
        desk.stash_active_editor();
        let before = desk.page().filter(|_| new.is_none()).cloned();
        if let Some(ref p) = before
            && !p.document.write_policy.is_writable()
        {
            self.error = Some(p.document.write_policy.reason_text().into());
            cx.notify();
            return false;
        }
        let Some(kind) = new.or_else(|| before.as_ref().map(|p| p.document.kind)) else {
            return false;
        };
        let is_script = before
            .as_ref()
            .is_some_and(|p| p.document.format.is_script());
        let mode = if is_script {
            EditorMode::Script
        } else {
            EditorMode::Markdown
        };
        let view_mode = if is_script || (new.is_none() && desired_mode == DocViewMode::Source) {
            DocViewMode::Source
        } else {
            DocViewMode::Split
        };
        let ext_default = before
            .as_ref()
            .and_then(|p| p.document.format.script_ext())
            .unwrap_or("md")
            .to_owned();
        let filename_default = before
            .as_ref()
            .and_then(|p| p.path.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let id = before
            .as_ref()
            .map(|p| p.document.key.id.clone())
            .unwrap_or_else(Draft::suggested_id);
        let draft_key = before
            .as_ref()
            .map(|p| p.document.key.id.clone())
            .unwrap_or_else(|| format!("@new:{id}"));
        let opened_stamp = before
            .as_ref()
            .and_then(|p| desk.opened.vault.check_file_stamp(&p.path).ok());
        let title = before
            .as_ref()
            .map(|p| p.document.title.clone())
            .unwrap_or_default();
        let tags_default = before
            .as_ref()
            .map(|p| p.document.tags.join(", "))
            .unwrap_or_default();
        let body_text = before
            .as_ref()
            .map(|p| p.body().replace("\r\n", "\n"))
            .unwrap_or_default();
        let raw_default = before
            .as_ref()
            .map(|p| p.raw.to_string())
            .unwrap_or_default();
        let raw_state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(false)
                .searchable(true)
                .default_value(raw_default)
        });
        let body_state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(true)
                .searchable(true)
                .default_value(body_text)
        });
        let filename = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("文件名（不含扩展名）")
                .default_value(filename_default)
        });
        let extension = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("扩展名（如 md、sql、sh）")
                .default_value(ext_default)
        });
        let id_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("唯一文档 ID")
                .default_value(id)
        });
        let title_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("文档标题")
                .default_value(title)
        });
        let slug_in = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选简短需求概述（留空按标题推导）")
        });
        let tags_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("逗号分隔，写入文档 Frontmatter tags")
                .default_value(tags_default)
        });
        let body_watch = Self::subscribe_editor_body(&body_state, cx);
        let raw_watch = Self::subscribe_editor_raw(&raw_state, cx);
        let meta_watches = Self::subscribe_editor_meta(
            &[&filename, &extension, &id_in, &title_in, &slug_in, &tags_in],
            cx,
        );
        let editor = Editor {
            draft_key,
            mode,
            view_mode,
            opened_stamp,
            disk_changed: false,
            dirty: new.is_some(),
            raw: raw_state,
            yaml: is_script || (new.is_none() && view_mode == DocViewMode::Source),
            before,
            kind,
            target_dir: None,
            owner_req: None,
            filename,
            extension,
            id: id_in,
            title: title_in,
            slug: slug_in,
            tags: tags_in,
            body: body_state,
            conflict: None,
            wiki_suggest: None,
            split_preview_doc: None,
            _preview_task: None,
            _body_watch: body_watch,
            _raw_watch: raw_watch,
            _meta_watches: meta_watches,
        };
        if is_script || view_mode == DocViewMode::Source {
            editor.raw.read(cx).focus_handle(cx).focus(window, cx);
        } else if new.is_some() {
            editor.title.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            editor.body.read(cx).focus_handle(cx).focus(window, cx);
        }
        desk.editor = Some(editor);
        desk.schedule_split_preview(cx);
        self.error = None;
        cx.notify();
        true
    }

    /// 在指定目录（如需求会话目录或知识库目录）下新建 Markdown 子文档或脚本文件。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn start_new_file_editor(
        &mut self,
        mode: EditorMode,
        kind: Kind,
        target_dir: Option<PathBuf>,
        owner_req: Option<String>,
        ext_hint: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy()
            || self
                .desk
                .as_ref()
                .is_some_and(|d| d.editor.is_some() || d.code.is_some())
        {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        if desk.frozen.is_some() {
            return;
        }
        let seq_prefix = owner_req.as_deref().map(|req_id| {
            let layout = desk.opened.vault.layout();
            let seq = desk.opened.shelf.library.next_session_seq(req_id, layout);
            layout.session_docs.format_prefix(seq)
        });
        let suggested_name = seq_prefix
            .as_deref()
            .map(|p| {
                if mode == EditorMode::Script {
                    format!("{p}脚本")
                } else {
                    format!("{p}补充说明")
                }
            })
            .unwrap_or_default();
        let initial_body = if mode == EditorMode::Script {
            match ext_hint {
                "sql" => "-- 说明：请勿在此写入生产密码或密钥\nSELECT 1;\n",
                "sh" => "#!/usr/bin/env bash\nset -euo pipefail\n",
                "py" => "\"\"\"说明：请勿在此写入生产密码或密钥\"\"\"\n",
                _ => "",
            }
        } else {
            "# 新文档\n\n"
        };
        let doc_id = Draft::suggested_id();
        let body_state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(true)
                .searchable(true)
                .default_value(initial_body.to_owned())
        });
        let raw_state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(false)
                .searchable(true)
                .default_value(initial_body.to_owned())
        });
        let filename = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("文件名（如：01-调研分析 或 02-存量清理）")
                .default_value(suggested_name)
        });
        let extension = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("扩展名（如 sql、sh、py、md）")
                .default_value(ext_hint.to_owned())
        });
        let id_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("唯一文档 ID")
                .default_value(doc_id.clone())
        });
        let title_in = cx.new(|cx| InputState::new(window, cx).placeholder("文档标题"));
        let slug_in = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选简短需求概述（留空按标题推导）")
        });
        let tags_in = cx.new(|cx| {
            InputState::new(window, cx).placeholder("逗号分隔，写入文档 Frontmatter tags")
        });
        let body_watch = Self::subscribe_editor_body(&body_state, cx);
        let raw_watch = Self::subscribe_editor_raw(&raw_state, cx);
        let meta_watches = Self::subscribe_editor_meta(
            &[&filename, &extension, &id_in, &title_in, &slug_in, &tags_in],
            cx,
        );
        let editor = Editor {
            draft_key: format!("@new:{doc_id}"),
            mode,
            view_mode: if mode == EditorMode::Script {
                DocViewMode::Source
            } else {
                DocViewMode::Split
            },
            before: None,
            opened_stamp: None,
            disk_changed: false,
            dirty: true,
            kind,
            target_dir,
            owner_req,
            filename,
            extension,
            id: id_in,
            title: title_in,
            slug: slug_in,
            tags: tags_in,
            body: body_state,
            raw: raw_state,
            yaml: mode == EditorMode::Script,
            conflict: None,
            wiki_suggest: None,
            split_preview_doc: None,
            _preview_task: None,
            _body_watch: body_watch,
            _raw_watch: raw_watch,
            _meta_watches: meta_watches,
        };
        editor.filename.read(cx).focus_handle(cx).focus(window, cx);
        desk.stash_active_editor();
        desk.editor = Some(editor);
        desk.schedule_split_preview(cx);
        self.error = None;
        cx.notify();
    }

    /// 仅由保存按钮发起持久化。用户核对的打开版传至锁内，冲突不替换编辑器。
    pub(in crate::preview) fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desk) = &self.desk else { return };
        let Some(editor) = &desk.editor else { return };
        let before = editor.before.clone();
        let mode = editor.mode;
        let target_dir = editor.target_dir.clone();
        let text = if before.is_some() {
            match editor.local(desk, cx) {
                Ok(t) => Some(t),
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let filename_raw = editor.filename.read(cx).value().trim().to_owned();
        let ext_raw = editor
            .extension
            .read(cx)
            .value()
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let raw_script = editor.raw.read(cx).value().to_string();
        let slug_raw = editor.slug.read(cx).value().trim().to_owned();
        let tags_raw = editor.tags.read(cx).value().to_string();
        let mut draft = Draft {
            id: editor.id.read(cx).value().trim().into(),
            title: editor.title.read(cx).value().to_string(),
            slug: (!slug_raw.is_empty()).then_some(slug_raw.clone()),
            tags: gitspace_domain::documents::normalize_tags(
                tags_raw.split([',', '，', ';', '；']).map(str::to_owned),
            ),
            body: editor.body.read(cx).value().to_string(),
            kind: editor.kind,
        };
        let db = self.workspace_db().ok();
        let ws_key = desk.opened.vault.workspace();
        let vault = desk.opened.vault.clone();
        let shelf = desk.opened.shelf.clone();
        self.run("保存文档", None, window, cx, move |_| {
            let result = match before {
                Some(before) => save_raw(
                    &vault,
                    before,
                    text.ok_or_else(|| io::Error::other("编辑原文缺失"))?,
                ),
                None if mode == EditorMode::Script || target_dir.is_some() => {
                    let ext = if ext_raw.is_empty() {
                        if mode == EditorMode::Script {
                            "sql".to_owned()
                        } else {
                            "md".to_owned()
                        }
                    } else {
                        ext_raw
                    };
                    if !valid_extension(&ext) {
                        return Err(io::Error::new(io::ErrorKind::InvalidInput, "扩展名不合法"));
                    }
                    let stem = if filename_raw.is_empty() {
                        draft.title.trim().to_owned()
                    } else {
                        filename_raw
                    };
                    if stem.is_empty()
                        || stem.contains('/')
                        || stem.contains('\\')
                        || stem.contains("..")
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "文件名不能为空且不能包含路径分隔符",
                        ));
                    }
                    let fname = if stem.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
                        stem
                    } else {
                        format!("{stem}.{ext}")
                    };
                    let rel_dir =
                        target_dir.unwrap_or_else(|| PathBuf::from(&vault.layout().knowledge));
                    let rel_path = if rel_dir.as_os_str().is_empty() {
                        PathBuf::from(&fname)
                    } else {
                        rel_dir.join(&fname)
                    };
                    let content = if mode == EditorMode::Script {
                        raw_script
                    } else {
                        let base = if draft.body.trim_start().starts_with('#')
                            || draft.title.trim().is_empty()
                        {
                            draft.body.clone()
                        } else {
                            format!("# {}\n\n{}", draft.title.trim(), draft.body)
                        };
                        if draft.tags.is_empty() {
                            base
                        } else {
                            gitspace_domain::documents::Document::upsert_tags(
                                &base,
                                vault.layout(),
                                &draft.tags,
                            )
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
                        }
                    };
                    create_file_document(&vault, rel_path, content)
                }
                None => {
                    if draft.kind == Kind::Requirement
                        && let Some(db) = db.as_ref()
                        && let Ok(inputs) = PolicyStore::inputs(db, ws_key, Source::Active)
                    {
                        let effective = inputs
                            .active
                            .resolve_with_global(
                                Some(&inputs.global),
                                ".",
                                None,
                                &Evidence::default(),
                                &[],
                            )
                            .map_err(io::Error::other)?;
                        let (style, max_chars) = slug_policy(&effective)
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                        let explicit = (!slug_raw.is_empty()).then_some(slug_raw.as_str());
                        if style != SlugStyle::DocSlug || explicit.is_some() {
                            match resolve_slug(explicit, None, Some(&draft.title), style, max_chars)
                            {
                                Ok(resolved) => draft.slug = Some(resolved),
                                Err(msg) => {
                                    return Err(io::Error::new(io::ErrorKind::InvalidInput, msg));
                                }
                            }
                        }
                    }
                    create_document(&vault, &draft)
                }
            };
            let response = match result {
                Ok(page) => {
                    let current = vault
                        .refresh(Some(&shelf), false)
                        .map(Arc::new)
                        .map_err(|e| io::Error::other(format!("原文已保存，刷新失败 · {e}")));
                    Response::Updated(current, Some(page.document.key.id.clone()))
                }
                Err(SaveError::Conflict(conflict)) => Response::Conflict(conflict),
                Err(SaveError::Refused(error)) => return Err(error),
            };
            Ok(response.outcome())
        });
    }

    /// 明确放弃后读取最新磁盘版本，移除当前文档的草稿缓冲而不影响其他文档缓冲。
    pub(in crate::preview) fn discard_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let empty_after = if let Some(desk) = &mut self.desk {
            if let Some(ed) = desk.editor.take() {
                desk.draft_buffers.remove(&ed.draft_key);
            }
            if desk.draft_buffers.is_empty() {
                desk.autosave_task = None;
                desk.autosave_status = None;
            }
            window.focus(&self.focus, cx);
            Some(desk.draft_buffers.is_empty())
        } else {
            None
        };
        if let Some(empty) = empty_after {
            self.sync_drafts_to_disk_quiet(cx);
            if empty {
                self.refresh_documents(true, false, window, cx);
            } else {
                cx.notify();
            }
            self.flush_pending_refreshes(window, cx);
        }
    }

    /// 以指定目标标题预填新建知识文档（供断链「创建目标」与局部图谱占位节点点击复用）。
    pub(in crate::preview) fn start_new_knowledge_prefilled(
        &mut self,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.start_editor_with_mode(Some(Kind::Knowledge), DocViewMode::Split, window, cx) {
            return;
        }
        if let Some(desk) = &mut self.desk
            && let Some(ed) = &desk.editor
            && ed.before.is_none()
        {
            ed.title
                .update(cx, |s, cx| s.set_value(title.clone(), window, cx));
            ed.body.update(cx, |s, cx| {
                s.set_value(format!("# {title}\n\n"), window, cx);
            });
            desk.schedule_split_preview(cx);
        }
        cx.notify();
    }

    /// 切换文档视图左侧栏显隐并持久化到 `ui-state.json`（`⌘B`）。
    pub(in crate::preview) fn toggle_doc_sidebar(&mut self, cx: &mut Context<Self>) {
        if let Some(desk) = &mut self.desk {
            desk.sidebar_visible = !desk.sidebar_visible;
            self.ui_state.doc_sidebar_visible = Some(desk.sidebar_visible);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// `⌘E`：在「阅读」与「分屏」之间快捷切换（脚本文档改为「阅读 ↔ 源码」）。
    pub(in crate::preview) fn doc_toggle_split(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view != PrimaryView::Documents || w.has_active_dialog(cx) {
            return;
        }
        let is_image = self
            .desk
            .as_ref()
            .and_then(|d| d.page())
            .is_some_and(|p| p.document.format.is_image());
        if is_image {
            return;
        }
        let is_script = self
            .desk
            .as_ref()
            .and_then(|d| d.page())
            .is_some_and(|p| p.document.format.is_script());
        let next = if is_script {
            if self.desk.as_ref().is_some_and(|d| d.editor.is_some()) {
                DocViewMode::Reading
            } else {
                DocViewMode::Source
            }
        } else if self.desk.as_ref().is_some_and(|d| {
            d.editor
                .as_ref()
                .is_some_and(|e| e.view_mode == DocViewMode::Split)
        }) {
            DocViewMode::Reading
        } else {
            DocViewMode::Split
        };
        self.switch_view_mode(next, w, cx);
    }

    /// `⌘⇧E`：循环切换「阅读 → 分屏 → 源码」（脚本文档跳过「分屏」）。
    pub(in crate::preview) fn doc_cycle_mode(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view != PrimaryView::Documents || w.has_active_dialog(cx) {
            return;
        }
        let is_image = self
            .desk
            .as_ref()
            .and_then(|d| d.page())
            .is_some_and(|p| p.document.format.is_image());
        if is_image {
            return;
        }
        let is_script = self
            .desk
            .as_ref()
            .and_then(|d| d.page())
            .is_some_and(|p| p.document.format.is_script());
        let cur = self
            .desk
            .as_ref()
            .and_then(|d| d.editor.as_ref())
            .map(|e| e.view_mode)
            .unwrap_or(DocViewMode::Reading);
        let next = if is_script {
            match cur {
                DocViewMode::Reading => DocViewMode::Source,
                _ => DocViewMode::Reading,
            }
        } else {
            match cur {
                DocViewMode::Reading => DocViewMode::Split,
                DocViewMode::Split => DocViewMode::Source,
                DocViewMode::Source => DocViewMode::Reading,
            }
        };
        self.switch_view_mode(next, w, cx);
    }

    /// `⌘S`：仅在文档视图编辑态下显式保存当前激活文档。
    pub(in crate::preview) fn doc_save_active(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents
            && !w.has_active_dialog(cx)
            && self.desk.as_ref().is_some_and(|d| d.editor.is_some())
        {
            self.save_editor(w, cx);
        }
    }

    /// `⌘N`：仅在文档视图下新建知识文档。
    pub(in crate::preview) fn doc_new_knowledge(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents && !w.has_active_dialog(cx) {
            self.start_editor(Some(Kind::Knowledge), w, cx);
        }
    }

    /// `⌘[`：文档视图后退。
    pub(in crate::preview) fn doc_nav_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents && !w.has_active_dialog(cx) {
            self.go_back_document(w, cx);
        }
    }

    /// `⌘]`：文档视图前进。
    pub(in crate::preview) fn doc_nav_forward(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents && !w.has_active_dialog(cx) {
            self.go_forward_document(w, cx);
        }
    }

    /// 只从当前核验失败的路径中读取，原文没有任何保存入口。
    pub(in crate::preview) fn inspect_issue(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &self.desk else { return };
        if !desk.opened.shelf.library.issues.contains_key(&path) {
            return;
        }
        let vault = desk.opened.vault.clone();
        self.run("读取待核对原文", None, window, cx, move |_| {
            Ok(
                Response::Original(path.display().to_string(), vault.read_original(&path)?)
                    .outcome(),
            )
        });
    }
}
