//! Git 批注、外部终端、AI 提交说明与提交前风险检查。

use super::*;

impl WorkspacePreview {
    /// 刷新工作区变更页快捷栏所需的命令列表，并在尚未加载需求库时静默读取。
    pub(in crate::preview) fn refresh_changes_context(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_git_quick_commands(cx);
        if self.board.is_none() {
            self.read_work(false, w, cx);
        }
    }

    /// 以结构化参数（不经 shell 拼接）在当前检出目录流式运行快捷命令并输出到后台会话终端。
    pub(in crate::preview) fn run_repo_argv(
        &mut self,
        title: Option<String>,
        args: Vec<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if args.is_empty() {
            return;
        }
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let checkout = p.snapshot.checkout.clone();
        let cwd = prof.workspace.root.path.join(&checkout.relative_path);
        let display = args.join(" ");
        self.spawn_git_terminal_exec(title, display, cwd, checkout, Ok(args), false, w, cx);
    }

    /// 将当前工作区的 Git 行级批注异步串行持久化写入本地 `git-annotations.json`。
    /// UI 状态先行更新以便连续操作保持期望基线；写入失败时若仍停留在同一检出与代次则回滚并提示错误。
    pub(in crate::preview) fn persist_git_annotations(
        &mut self,
        items: &[gitspace_workspace::GitLineAnnotation],
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(ws_key), Some(page)) = (self.workspace_key(), &self.git) else {
            return false;
        };
        let co = page.query.checkout.clone();
        if co.repo.workspace != ws_key {
            return false;
        }
        let db = match self.workspace_db() {
            Ok(db) => db,
            Err(error) => {
                self.receipt = None;
                self.error = Some(format!("批注未写入磁盘，请保留输入 · {error}"));
                return false;
            }
        };
        let prev_saved = page.annotations.saved.clone();
        let next_items = items.to_vec();
        let checkout_rel = co.relative_path.to_string_lossy().into_owned();
        let save_lock = Arc::clone(&self.annotations_save_lock);
        self.annotations_save_seq = self.annotations_save_seq.wrapping_add(1);
        let seq = self.annotations_save_seq;
        if let Some(p) = &mut self.git {
            p.annotations.saved = next_items.clone();
        }
        let task_prev = prev_saved.clone();
        let task_next = next_items.clone();
        let task = cx.background_spawn(async move {
            let _guard = save_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            db.save_checkout_annotations(ws_key, &checkout_rel, &task_prev, &task_next)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |owner, cx| {
            let result = task.await;
            if let Err(error) = result {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(ws_key) {
                        return;
                    }
                    if let Some(p) = &mut v.git
                        && Self::same_checkout(&p.query.checkout, &co)
                        && v.annotations_save_seq == seq
                    {
                        p.annotations.saved = prev_saved;
                    }
                    v.receipt = None;
                    v.error = Some(format!("批注未写入磁盘，请保留输入 · {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
        true
    }

    /// 生成 `YYYY-MM-DD HH:MM` 格式时间戳（无额外外部依赖）。
    pub(in crate::preview) fn now_annotation_timestamp() -> String {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let days = secs.div_euclid(86_400);
        let sod = secs.rem_euclid(86_400);
        let hour = sod / 3600;
        let min = (sod % 3600) / 60;
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = y + i64::from(m <= 2);
        format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
    }

    /// 打开新增或编辑代码行批注弹窗，保存后写入本地 v2 文件并在受管需求工作树同步 `review-notes.md`。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn open_line_annotation_dialog(
        &mut self,
        file_path: String,
        side_key: String,
        left: bool,
        line_no: usize,
        snippet: String,
        existing: Option<gitspace_workspace::GitLineAnnotation>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((
            expected_co,
            checkout_rel,
            linked_req_id,
            line_text,
            ctx_before,
            ctx_after,
            sync_ctx,
        )) = self.git.as_ref().map(|p| {
            let req_id = p.annotations.managed_req_id.clone().or_else(|| {
                self.find_linked_requirement(&p.snapshot.checkout, &p.snapshot.head)
                    .map(|(id, _, _, _)| id)
            });
            let (lt, cb, ca) = if side_key.starts_with("file:") {
                let lines = &p.repo_files.preview_lines;
                (
                    lines
                        .get(line_no.saturating_sub(1))
                        .cloned()
                        .unwrap_or_default(),
                    line_no.checked_sub(2).and_then(|i| lines.get(i)).cloned(),
                    lines.get(line_no).cloned(),
                )
            } else {
                p.detail
                    .patch
                    .anchor_context_for_line(left, line_no)
                    .unwrap_or_else(|| (snippet.clone(), None, None))
            };
            let sync = (p.annotations.managed_req_id.is_some() && p.mode == GitMode::Changes)
                .then(|| {
                    p.detail
                        .row
                        .and_then(|i| p.detail.files.get(i).cloned())
                        .map(|ch| (p.query.checkout.clone(), ch))
                })
                .flatten();
            (
                p.query.checkout.clone(),
                p.query.checkout.relative_path.display().to_string(),
                req_id,
                lt,
                cb,
                ca,
                sync,
            )
        })
        else {
            return;
        };
        let ticket = self.ticket;
        let is_edit = existing.is_some();
        let initial_body = existing.as_ref().map_or("", |n| n.body.as_str()).to_owned();
        let body_input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(4)
                .placeholder("输入代码批注内容（支持多行）")
                .default_value(initial_body)
        });
        // 对话框限高，保存仍使用实际选段；超限时明确标出截断边界。
        let mut snippet_trimmed: String = snippet.chars().take(8192).collect();
        if snippet_trimmed.len() != snippet.len() {
            snippet_trimmed.push_str("…（选段已截断）");
        }
        let preview_text: String = snippet_trimmed.chars().take(480).collect();
        let side_label = if left { "左侧" } else { "右侧" };
        let header_loc = format!("{file_path} · {side_label} L{line_no}");
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let input_save = body_input.clone();
            let o_save = owner.clone();
            let co_save = checkout_rel.clone();
            let fp_save = file_path.clone();
            let sk_save = side_key.clone();
            let sn_save = snippet_trimmed.clone();
            let lt_save = line_text.clone();
            let cb_save = ctx_before.clone();
            let ca_save = ctx_after.clone();
            let req_save = linked_req_id.clone();
            let sync_save = sync_ctx.clone();
            let ex_save = existing.clone();
            let eco_save = expected_co.clone();
            dialog
                .w(px(520.))
                .title(if is_edit {
                    "编辑代码批注"
                } else {
                    "添加代码批注"
                })
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(
                            div()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(header_loc.clone()),
                        )
                        .when(!snippet_trimmed.is_empty(), |col| {
                            col.child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded(px(5.))
                                    .bg(cx.theme().muted.opacity(0.55))
                                    .border_1()
                                    .border_color(cx.theme().border.opacity(0.6))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .whitespace_normal()
                                    .id("annotation-selection-preview").max_h(px(140.)).overflow_y_scroll()
                                    .child(if preview_text.len() < snippet_trimmed.len() {format!("{preview_text}…")} else {preview_text.clone()}),
                            )
                        })
                        .child(Textarea::new(&body_input)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("anno-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("anno-save")
                                .small()
                                .primary()
                                .label("保存批注")
                                .on_click(move |_, w, cx| {
                                    let body = input_save.read(cx).value().trim().to_owned();
                                    if body.is_empty() {
                                        input_save.read(cx).focus_handle(cx).focus(w, cx);
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let co = co_save.clone();
                                    let fp = fp_save.clone();
                                    let sk = sk_save.clone();
                                    let sn = sn_save.clone();
                                    let lt = lt_save.clone();
                                    let cb = cb_save.clone();
                                    let ca = ca_save.clone();
                                    let req = req_save.clone();
                                    let sync = sync_save.clone();
                                    let ex = ex_save.clone();
                                    let eco = eco_save.clone();
                                    let _ = o_save.update(cx, |v, cx| {
                                        if v.ticket != ticket
                                            || !v.git.as_ref().is_some_and(|p| {
                                                Self::same_checkout(&p.query.checkout, &eco)
                                            })
                                        {
                                            return;
                                        }
                                        let mut new_local_id = None;
                                        let next_items = if let Some(p) = &mut v.git {
                                            if let Some(old) = ex {
                                                if let Some(slot) = p
                                                    .annotations
                                                    .items
                                                    .iter_mut()
                                                    .find(|n| n.id == old.id)
                                                {
                                                    slot.body = body.clone();
                                                }
                                            } else {
                                                let id = gitspace_application::review::Uuid::new_v4();
                                                new_local_id = Some(id);
                                                p.annotations.items.push(
                                                    gitspace_workspace::GitLineAnnotation {
                                                        id,
                                                        checkout_rel: co,
                                                        file_path: fp,
                                                        side_key: sk,
                                                        left,
                                                        line_no,
                                                        snippet: sn,
                                                        line_text: lt,
                                                        context_before: cb,
                                                        context_after: ca,
                                                        body: body.clone(),
                                                        resolved: false,
                                                        linked_req_id: req,
                                                        linked_note_id: None,
                                                        sync_state: if sync.is_some() {
                                                            gitspace_workspace::AnnotationSyncState::Pending
                                                        } else {
                                                            gitspace_workspace::AnnotationSyncState::LocalOnly
                                                        },
                                                        sync_error: None,
                                                        created_at: Self::now_annotation_timestamp(),
                                                    },
                                                );
                                            }
                                            if !p.annotations.open {
                                                p.annotations.open = true;
                                                p.detail.patch.layout = None;
                                            }
                                            Some(p.annotations.items.clone())
                                        } else {
                                            None
                                        };
                                        if let Some(items) = next_items && !v.persist_git_annotations(&items, cx) {
                                            cx.notify();
                                            return;
                                        }
                                        if let (Some(local_id), Some((target_co, target_ch))) =
                                            (new_local_id, sync)
                                        {
                                            let catalog = v.session.catalog.clone();
                                            let co_bg = target_co.clone();
                                            v.run_repo_write(
                                                &target_co,
                                                "同步批注至需求审阅",
                                                w,
                                                cx,
                                                move |db| {
                                                    let ws = LocalWorkspace::new(db, catalog);
                                                    match ws.sync_checkout_review_note(
                                                        &co_bg, &target_ch, left, line_no, body,
                                                    ) {
                                                        Ok(Some((req_id, note_id))) => Ok(
                                                            Response::AnnotationSynced {
                                                                checkout: co_bg,
                                                                local_id,
                                                                req_id,
                                                                note_id,
                                                            }
                                                            .outcome(),
                                                        ),
                                                        Ok(None) => Ok(
                                                            Response::AnnotationSyncNotice {
                                                                checkout: co_bg,
                                                                message: "已保存本地代码批注"
                                                                    .into(),
                                                            }
                                                            .outcome(),
                                                        ),
                                                        Err(err) => {
                                                            let msg = err.to_string();
                                                            let diverged = msg.contains("核销凭据不符")
                                                                || msg.contains("正文")
                                                                || msg.contains("归属");
                                                            Ok(Response::AnnotationSyncFailed {
                                                                checkout: co_bg,
                                                                local_id,
                                                                message: format!(
                                                                    "本地批注已保存；需求审阅文档未同步：{msg}"
                                                                ),
                                                                diverged,
                                                            }
                                                            .outcome())
                                                        }
                                                    }
                                                },
                                            );
                                        } else {
                                            v.receipt = Some("已保存代码批注".into());
                                        }
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 切换指定代码批注的解决状态并持久化；若关联受管需求批注，同时尝试官方核销。
    pub(in crate::preview) fn toggle_annotation_resolved(
        &mut self,
        id: gitspace_application::review::Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (next_items, resolve_sync) = if let Some(p) = &mut self.git {
            let mut sync = None;
            if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == id) {
                slot.resolved = !slot.resolved;
                if slot.resolved
                    && p.annotations.managed_req_id.is_some()
                    && let Some(note_id) = slot.linked_note_id
                {
                    sync = Some((p.query.checkout.clone(), note_id));
                } else if !slot.resolved && slot.linked_note_id.is_some() {
                    slot.sync_state = gitspace_workspace::AnnotationSyncState::Diverged;
                    slot.sync_error = Some("本地已重新打开，官方审阅文档需复核".into());
                }
            }
            (Some(p.annotations.items.clone()), sync)
        } else {
            (None, None)
        };
        if let Some(items) = next_items {
            if !self.persist_git_annotations(&items, cx) {
                cx.notify();
                return;
            }
            if let Some((target_co, note_id)) = resolve_sync {
                let catalog = self.session.catalog.clone();
                let co_bg = target_co.clone();
                self.run_repo_write(&target_co, "核销关联需求批注", w, cx, move |db| {
                    let ws = LocalWorkspace::new(db, catalog);
                    match ws.resolve_checkout_review_note(&co_bg, note_id) {
                        Ok(true) => Ok(Response::AnnotationSyncNotice {
                            checkout: co_bg,
                            message: "已解决并核销需求审阅批注".into(),
                        }
                        .outcome()),
                        Ok(false) => Ok(Response::AnnotationSyncNotice {
                            checkout: co_bg,
                            message: "已标记本地批注为已解决".into(),
                        }
                        .outcome()),
                        Err(err) => {
                            let msg = err.to_string();
                            let diverged = msg.contains("核销凭据不符")
                                || msg.contains("正文")
                                || msg.contains("归属");
                            Ok(Response::AnnotationSyncFailed {
                                checkout: co_bg,
                                local_id: id,
                                message: format!("本地已标记解决；需求审阅文档需人工复核：{msg}"),
                                diverged,
                            }
                            .outcome())
                        }
                    }
                });
            }
            cx.notify();
        }
    }

    /// 重试同步未完成或失败的受管批注至官方 `review-notes.md`。
    pub(in crate::preview) fn retry_annotation_sync(
        &mut self,
        id: gitspace_application::review::Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((target_co, note, target_change)) = self.git.as_ref().and_then(|p| {
            let note = p.annotations.items.iter().find(|n| n.id == id)?.clone();
            let ch = p
                .detail
                .files
                .iter()
                .find(|c| c.path.display().to_string() == note.file_path)
                .cloned();
            Some((p.query.checkout.clone(), note, ch))
        }) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let co_bg = target_co.clone();
        if let Some(note_id) = note.linked_note_id {
            if !note.resolved {
                self.receipt = Some("官方审阅文档不支持反向重开，如需重置请先备份并重置".into());
                cx.notify();
                return;
            }
            self.run_repo_write(
                &target_co,
                "重试核销关联需求批注",
                w,
                cx,
                move |db| {
                    let ws = LocalWorkspace::new(db, catalog);
                    match ws.resolve_checkout_review_note(&co_bg, note_id) {
                        Ok(true) => Ok(Response::AnnotationSynced {
                            checkout: co_bg,
                            local_id: id,
                            req_id: note.linked_req_id.unwrap_or_default(),
                            note_id,
                        }
                        .outcome()),
                        Ok(false) => Ok(Response::AnnotationSyncNotice {
                            checkout: co_bg,
                            message: "当前检出非受管需求树，无需核销".into(),
                        }
                        .outcome()),
                        Err(err) => {
                            let msg = err.to_string();
                            let diverged = msg.contains("核销凭据不符")
                                || msg.contains("正文")
                                || msg.contains("归属");
                            Ok(Response::AnnotationSyncFailed {
                                checkout: co_bg,
                                local_id: id,
                                message: format!("重试核销失败：{msg}"),
                                diverged,
                            }
                            .outcome())
                        }
                    }
                },
            );
            return;
        }
        let Some(target_ch) = target_change else {
            self.error = Some("请先在文件列表中选中该批注所在文件，再重试同步".into());
            cx.notify();
            return;
        };
        self.run_repo_write(
            &target_co,
            "重试同步批注至需求审阅",
            w,
            cx,
            move |db| {
                let ws = LocalWorkspace::new(db, catalog);
                match ws.sync_checkout_review_note(
                    &co_bg,
                    &target_ch,
                    note.left,
                    note.line_no,
                    note.body,
                ) {
                    Ok(Some((req_id, note_id))) => Ok(Response::AnnotationSynced {
                        checkout: co_bg,
                        local_id: id,
                        req_id,
                        note_id,
                    }
                    .outcome()),
                    Ok(None) => Ok(Response::AnnotationSyncNotice {
                        checkout: co_bg,
                        message: "当前检出非受管需求树，仅保留本地批注".into(),
                    }
                    .outcome()),
                    Err(err) => {
                        let msg = err.to_string();
                        let diverged = msg.contains("核销凭据不符")
                            || msg.contains("正文")
                            || msg.contains("归属");
                        Ok(Response::AnnotationSyncFailed {
                            checkout: co_bg,
                            local_id: id,
                            message: format!("重试同步失败：{msg}"),
                            diverged,
                        }
                        .outcome())
                    }
                }
            },
        );
    }

    /// 备份并重置被外部修改导致校验失败的受管 `review-notes.md`。
    pub(in crate::preview) fn recover_review_notes(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target_co) = self.git.as_ref().map(|p| p.query.checkout.clone()) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let co_bg = target_co.clone();
        self.run_repo_write(&target_co, "备份并重置审阅文档", w, cx, move |db| {
            let ws = LocalWorkspace::new(db, catalog);
            let backup = ws.recover_external_review_notes(&co_bg)?;
            Ok(Response::AnnotationSyncNotice {
                checkout: co_bg,
                message: format!("已备份原审阅文档至 {} 并重置空台账", backup.display()),
            }
            .outcome())
        });
    }

    /// 更新偏移或孤立批注的锚点行号与上下文并持久化。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn reanchor_annotation(
        &mut self,
        id: gitspace_application::review::Uuid,
        left: bool,
        line_no: usize,
        line_text: String,
        context_before: Option<String>,
        context_after: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let next_items = if let Some(p) = &mut self.git {
            if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == id) {
                slot.left = left;
                slot.line_no = line_no;
                slot.snippet = line_text.trim().chars().take(160).collect();
                slot.line_text = line_text;
                slot.context_before = context_before;
                slot.context_after = context_after;
            }
            Some(p.annotations.items.clone())
        } else {
            None
        };
        if let Some(items) = next_items {
            self.persist_git_annotations(&items, cx);
            self.receipt = Some(format!("已更新批注锚点至 L{line_no}"));
            cx.notify();
        }
    }

    /// 删除指定代码批注并持久化。
    pub(in crate::preview) fn delete_annotation(
        &mut self,
        id: gitspace_application::review::Uuid,
        cx: &mut Context<Self>,
    ) {
        let next_items = if let Some(p) = &mut self.git {
            p.annotations.items.retain(|n| n.id != id);
            Some(p.annotations.items.clone())
        } else {
            None
        };
        if let Some(items) = next_items {
            self.persist_git_annotations(&items, cx);
            cx.notify();
        }
    }

    /// 跳转到指定批注对应的文件与源码行（跨文件优先按路径+侧键匹配，自动展开折叠并居中滚动）。
    pub(in crate::preview) fn jump_to_annotation(
        &mut self,
        note: gitspace_workspace::GitLineAnnotation,
        target_line_no: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.git else { return };
        if note.checkout_rel != page.query.checkout.relative_path.display().to_string() {
            return;
        }
        // 文件不在本次差异时，不得将其行号误用到当前文件。
        if page.mode == GitMode::Files
            || note.side_key.starts_with("file:")
            || !page
                .detail
                .files
                .iter()
                .any(|c| c.path.to_string_lossy() == note.file_path)
        {
            let path = PathBuf::from(&note.file_path);
            if gitspace_domain::history::work_path(&path) {
                page.annotations.preview_jump = Some((path.clone(), target_line_no));
                self.open_in_repo_files(path, w, cx);
            }
            return;
        }
        let switch_to = self.git.as_ref().and_then(|p| {
            let cur_file = p.detail.row.and_then(|i| p.detail.files.get(i));
            if let Some(cur) = cur_file
                && cur.path.display().to_string() == note.file_path
                && diff::side_key(&cur.side) == note.side_key
            {
                return None;
            }
            p.detail
                .files
                .iter()
                .position(|c| {
                    c.path.display().to_string() == note.file_path
                        && diff::side_key(&c.side) == note.side_key
                })
                .or_else(|| {
                    p.detail
                        .files
                        .iter()
                        .position(|c| c.path.display().to_string() == note.file_path)
                })
        });
        if let Some(idx) = switch_to {
            if let Some(p) = &mut self.git {
                p.annotations.pending_jump =
                    Some((note.file_path.clone(), note.left, target_line_no));
            }
            self.git_patch(idx, w, cx);
            return;
        }
        if let Some(p) = &mut self.git {
            let show_sign =
                diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style).show_sign();
            let syntax_on = self.ui_state.git_syntax_highlight;
            let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8);
            p.reflow(show_sign, syntax_on, tab_width, w, cx);
            if let Some(row_idx) = p
                .detail
                .patch
                .reveal_and_row_for_side_line(note.left, target_line_no)
            {
                p.patch_scroll
                    .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
                cx.notify();
            }
        }
    }

    /// 将当前检出中未解决的代码批注导出为 Markdown 并复制到剪贴板。
    pub(in crate::preview) fn copy_open_annotations_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let co_rel = p.query.checkout.relative_path.display().to_string();
        let open: Vec<&gitspace_workspace::GitLineAnnotation> = p
            .annotations
            .items
            .iter()
            .filter(|n| n.checkout_rel == co_rel && !n.resolved)
            .collect();
        if open.is_empty() {
            self.receipt = Some("当前检出暂无未解决批注".into());
            cx.notify();
            return;
        }
        let mut md = String::new();
        for n in &open {
            let side = if n.left { "旧" } else { "新" };
            md.push_str(&format!(
                "- `{}:L{}` ({side}) — {}\n",
                n.file_path, n.line_no, n.body
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        self.receipt = Some(format!("已复制 {} 条未解决批注", open.len()));
        cx.notify();
    }

    /// 弹出确认对话框后在当前检出目录运行已配置仓库命令；若相同命令已在后台运行则直接聚焦实时日志。
    pub(in crate::preview) fn confirm_git_quick_command(
        &mut self,
        cmd: super::ops::repo_ops::RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let cwd = prof
            .workspace
            .root
            .path
            .join(&p.snapshot.checkout.relative_path);
        let cmd_text = cmd.args.join(" ");
        if let Some(existing_id) = self
            .bg_runs
            .iter()
            .find(|r| r.is_running() && r.cwd == cwd && r.display_cmd == cmd_text)
            .map(|r| r.id)
        {
            self.focus_bg_run(existing_id, w, cx);
            return;
        }
        let repo_rel = self.primary_repo_rel(&p.snapshot.checkout);
        let repo_display = match self.workspace_root_path() {
            Some(root) => super::format_repo_key_display(root, &repo_rel),
            None => repo_rel.clone(),
        };
        let cwd_text = cwd.display().to_string();
        let cmd_name = cmd.name.clone();
        let cmd_name_run = cmd_name.clone();
        let kind_label = cmd.kind_label();
        let source = cmd.source.clone();
        let args = cmd.args.clone();
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_run = owner.clone();
            let argv = args.clone();
            let cmd_title = cmd_name_run.clone();
            let fields = [
                ("目标仓库", repo_display.clone()),
                ("工作目录", cwd_text.clone()),
                ("命令与参数", cmd_text.clone()),
                ("来源类别", format!("{kind_label} · {source}")),
            ];
            let mut card = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            for (i, (k, val)) in fields.iter().enumerate() {
                card = card.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_3()
                        .items_start()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .w(px(76.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(*k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .whitespace_normal()
                                .child(val.clone()),
                        ),
                );
            }
            dialog
                .width(px(580.))
                .title(format!("运行快捷命令 · {cmd_name}"))
                .description("将在当前检出目录以参数数组方式执行（不经 shell 拼接），输出显示在底部内置终端。")
                .child(card)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("chg-cmd-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("chg-cmd-go")
                                .small()
                                .primary()
                                .label("执行")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let argv = argv.clone();
                                    let title = cmd_title.clone();
                                    let _ = o_run.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            v.run_repo_argv(Some(title), argv, w, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 在当前仓库生效的自定义默认终端打开当前检出目录。
    pub(in crate::preview) fn open_external_terminal(&mut self, cx: &mut Context<Self>) {
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let cwd = prof
            .workspace
            .root
            .path
            .join(&p.snapshot.checkout.relative_path);
        let rel = p.snapshot.checkout.relative_path.display().to_string();
        let branch = match &p.snapshot.head {
            gitspace_domain::Head::Branch(name) => Some(name.clone()),
            gitspace_domain::Head::Detached(_) => None,
        };
        self.open_path_in_external(cwd, &rel, branch.as_deref(), None, true, cx);
    }

    /// 调用配置的第三方 AI Agent，基于当前仓库脱敏变更在工作区级后台任务中流式异步生成提交说明。
    /// 切换仓库页签或一级视图不会中止请求；任务归属按 `workspace_key + job_id` 校验，彻底避免 `ticket` 变更导致永久锁死。
    pub(in crate::preview) fn generate_commit_message(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.generate_commit_message_with_options(None, w, cx);
    }

    /// 带可选微调指令触发流式可取消的 AI 提交说明生成（绝不自动提交或推送）。
    pub(in crate::preview) fn generate_commit_message_with_options(
        &mut self,
        refine_instruction: Option<&'static str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(db) = self.workspace_db() else {
            return;
        };
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let expected_checkout = p.snapshot.checkout.clone();
        if self.is_ai_generating_for(&expected_checkout) {
            return;
        }
        let repo_root = prof
            .workspace
            .root
            .path
            .join(&expected_checkout.relative_path);
        let job_key = expected_checkout.git_dir.clone();
        let repo_label = self.repo_short_name(expected_checkout.relative_path.as_path());
        let expected_ws_key = self.workspace_key();
        let branch = match &p.snapshot.head {
            gitspace_domain::Head::Branch(name) => name.clone(),
            gitspace_domain::Head::Detached(oid) => {
                let short: String = oid.chars().take(8).collect();
                format!("HEAD@{short}")
            }
        };
        let previous_draft = refine_instruction
            .is_some()
            .then(|| p.commit_msg.read(cx).value().trim().to_owned())
            .filter(|s| !s.is_empty());
        let opts = gitspace_workspace::CommitPromptOptions {
            template: self.commit_hub.commit_template,
            amend: p.commit_amend,
            refine_instruction: refine_instruction.map(str::to_owned),
            previous_draft,
        };
        let agent_override = self.commit_hub.selected_agent_id.clone();
        let job_id = self.commit_hub.alloc_job_id();
        let cancel = gitspace_workspace::CancelToken::new();
        let stream_preview = Arc::new(std::sync::Mutex::new(String::new()));
        let done_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.commit_hub.jobs.insert(
            job_key.clone(),
            AiCommitJobState::Running {
                job_id,
                repo_label: repo_label.clone(),
                cancel: cancel.clone(),
                stream_preview: stream_preview.clone(),
            },
        );
        self.receipt = Some(if refine_instruction.is_some() {
            format!("已在后台启动 AI 微调提交说明 · {repo_label}")
        } else {
            format!("已在后台启动 AI 生成提交说明 · {repo_label}")
        });
        cx.notify();

        let bg_cancel = cancel.clone();
        let bg_stream = stream_preview.clone();
        let bg_done = done_flag.clone();
        let task = cx.background_spawn(async move {
            let res = gitspace_workspace::facade::generate_ai_commit_message_streaming(
                &db,
                &repo_root,
                &branch,
                agent_override.as_deref(),
                &opts,
                Some(&bg_cancel),
                &mut |chunk| {
                    if let Ok(mut guard) = bg_stream.lock()
                        && guard.len() < 32 * 1024
                    {
                        guard.push_str(chunk);
                    }
                },
            );
            bg_done.store(true, std::sync::atomic::Ordering::Release);
            res
        });

        // 轻量流式预览刷新循环：仅在增量文本变长时触发 `cx.notify()`，结束或取消即退出。
        let poll_cancel = cancel.clone();
        let poll_stream = stream_preview.clone();
        let poll_done = done_flag.clone();
        cx.spawn_in(w, async move |owner, cx| {
            let mut last_len = 0usize;
            while !poll_done.load(std::sync::atomic::Ordering::Acquire)
                && !poll_cancel.is_cancelled()
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let cur_len = poll_stream.lock().map(|s| s.len()).unwrap_or(0);
                if cur_len != last_len {
                    last_len = cur_len;
                    let _ = cx.update(|_, cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            }
        })
        .detach();

        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != expected_ws_key {
                        return;
                    }
                    let still_mine = matches!(
                        v.commit_hub.jobs.get(&job_key),
                        Some(AiCommitJobState::Running { job_id: cur, .. }) if *cur == job_id
                    );
                    if !still_mine {
                        return;
                    }
                    v.commit_hub.jobs.remove(&job_key);
                    if let Err(ref e) = result
                        && e.kind() == std::io::ErrorKind::Interrupted
                    {
                        v.receipt = Some("已停止 AI 生成提交说明".into());
                        cx.notify();
                        return;
                    }
                    let is_active = v
                        .git
                        .as_ref()
                        .is_some_and(|p| p.snapshot.checkout.git_dir == job_key);
                    let is_ok = result.is_ok();
                    if is_active {
                        if let Some(p) = &mut v.git {
                            match result {
                                Ok((agent_name, text)) => {
                                    let amend = p.commit_amend;
                                    p.commit_msg
                                        .update(cx, |s, cx| s.set_value(text.clone(), w, cx));
                                    v.commit_hub.drafts.insert(job_key, (text, amend));
                                    v.receipt = Some(format!("已由 {agent_name} 生成提交说明"));
                                    v.error = None;
                                    if v.active_view != PrimaryView::Git {
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Success,
                                            title: format!("AI 已生成提交说明 · {repo_label}"),
                                            message: format!(
                                                "已由 {agent_name} 生成并回填至当前仓库提交框。"
                                            ),
                                            action: spatial::NotifyAction::None,
                                        });
                                    }
                                }
                                Err(e) => {
                                    let err_text = e.to_string();
                                    v.error = Some(format!("AI 生成失败 · {err_text}"));
                                    if v.active_view != PrimaryView::Git {
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Error,
                                            title: format!("AI 生成提交说明失败 · {repo_label}"),
                                            message: err_text,
                                            action: spatial::NotifyAction::None,
                                        });
                                    }
                                }
                            }
                        }
                    } else {
                        match result {
                            Ok((agent_name, text)) => {
                                let saved_amend = v
                                    .commit_hub
                                    .drafts
                                    .get(&job_key)
                                    .is_some_and(|(_, a)| *a);
                                v.commit_hub.jobs.insert(
                                    job_key.clone(),
                                    AiCommitJobState::Ready {
                                        agent_name: agent_name.clone(),
                                        message: text.clone(),
                                    },
                                );
                                v.commit_hub.drafts.insert(job_key, (text, saved_amend));
                                cx.emit(WorkspaceEvent::Notify {
                                    level: spatial::NotifyLevel::Success,
                                    title: format!("AI 已生成提交说明 · {repo_label}"),
                                    message: format!(
                                        "已由 {agent_name} 在后台生成完成，切回该仓库页签即可查看并提交。"
                                    ),
                                    action: spatial::NotifyAction::None,
                                });
                            }
                            Err(e) => {
                                let err_text = e.to_string();
                                v.commit_hub
                                    .jobs
                                    .insert(job_key, AiCommitJobState::Failed(err_text.clone()));
                                cx.emit(WorkspaceEvent::Notify {
                                    level: spatial::NotifyLevel::Error,
                                    title: format!("AI 生成提交说明失败 · {repo_label}"),
                                    message: err_text,
                                    action: spatial::NotifyAction::None,
                                });
                            }
                        }
                    }
                    v.dispatch_domain_event(
                        runtime::DomainEvent::AiCommitFinished {
                            repo_rel: repo_label,
                            success: is_ok,
                        },
                        w,
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// 决策 4A：显式按需对当前检出已暂存且脱敏的 Diff 执行 AI 风险自检（绝不自动提交或推送）。
    pub(in crate::preview) fn run_pre_commit_risk_check(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(db) = self.workspace_db() else {
            return;
        };
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let expected_checkout = p.snapshot.checkout.clone();
        if matches!(
            self.commit_hub.risk_jobs.get(&expected_checkout.git_dir),
            Some(RiskCheckJobState::Running { .. })
        ) {
            return;
        }
        let repo_root = prof
            .workspace
            .root
            .path
            .join(&expected_checkout.relative_path);
        let job_key = expected_checkout.git_dir.clone();
        let repo_label = self.repo_short_name(expected_checkout.relative_path.as_path());
        let expected_ws_key = self.workspace_key();
        let branch = match &p.snapshot.head {
            gitspace_domain::Head::Branch(name) => name.clone(),
            gitspace_domain::Head::Detached(oid) => {
                let short: String = oid.chars().take(8).collect();
                format!("HEAD@{short}")
            }
        };
        let agent_override = self.commit_hub.selected_agent_id.clone();
        let job_id = self.commit_hub.alloc_job_id();
        let cancel = gitspace_workspace::CancelToken::new();
        self.commit_hub.risk_jobs.insert(
            job_key.clone(),
            RiskCheckJobState::Running {
                job_id,
                cancel: cancel.clone(),
            },
        );
        self.receipt = Some(format!(
            "已启动提交前 AI 自检（仅已暂存脱敏差异）· {repo_label}"
        ));
        cx.notify();

        let task = cx.background_spawn(async move {
            gitspace_workspace::facade::run_pre_commit_diff_risk_check(
                &db,
                &repo_root,
                &branch,
                agent_override.as_deref(),
                Some(&cancel),
            )
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != expected_ws_key {
                        return;
                    }
                    let still_mine = matches!(
                        v.commit_hub.risk_jobs.get(&job_key),
                        Some(RiskCheckJobState::Running { job_id: cur, .. }) if *cur == job_id
                    );
                    if !still_mine {
                        return;
                    }
                    match result {
                        Ok(report) => {
                            let count = report.findings.len();
                            v.commit_hub
                                .risk_jobs
                                .insert(job_key.clone(), RiskCheckJobState::Ready(report.clone()));
                            v.receipt = Some(format!(
                                "AI 自检完成（{} 个已暂存文件，发现 {count} 项风险）",
                                report.checked_files
                            ));
                            let is_active = v
                                .git
                                .as_ref()
                                .is_some_and(|p| p.snapshot.checkout.git_dir == job_key);
                            if is_active
                                && v.active_view == PrimaryView::Git
                                && !w.has_active_dialog(cx)
                            {
                                v.open_risk_report_dialog(report, w, cx);
                            }
                            cx.notify();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                            v.commit_hub.risk_jobs.remove(&job_key);
                            v.receipt = Some("已停止提交前 AI 自检".into());
                            cx.notify();
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            v.commit_hub
                                .risk_jobs
                                .insert(job_key, RiskCheckJobState::Failed(msg.clone()));
                            v.error = Some(format!("AI 自检失败 · {msg}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 展示提交前 AI 自检结构化风险报告弹窗，支持定位代码或一键转为行级批注。
    pub(in crate::preview) fn open_risk_report_dialog(
        &mut self,
        report: gitspace_workspace::DiffRiskReport,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(expected_co) = self.git.as_ref().map(|p| p.query.checkout.clone()) else {
            return;
        };
        let expected_ws_key = self.workspace_key();
        let owner = cx.weak_entity();
        let added_indices = cx.new(|_| BTreeSet::<usize>::new());
        let title = format!(
            "提交前 AI 风险自检 · {}（{} 个暂存文件 · {} 项提示）",
            report.agent_name,
            report.checked_files,
            report.findings.len()
        );
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let mut list = v_flex()
                .id("ai-risk-findings")
                .w_full()
                .min_w_0()
                .max_h(px(380.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .gap_2();
            if report.findings.is_empty() && report.parse_failed {
                list = list.child(shell::empty(
                    "triangle-alert",
                    "AI 返回结果未能解析为结构化报告",
                    "模型输出不符合 JSON 契约，不代表无风险；请参考下方摘要或重试。",
                    cx,
                ));
            } else if report.findings.is_empty() {
                list = list.child(shell::empty(
                    "circle-check",
                    "未发现明显风险",
                    "已暂存变更未检出高/中/低危问题，仍建议人工复核后再提交。",
                    cx,
                ));
            } else {
                for (idx, item) in report.findings.iter().enumerate() {
                    let tone = match item.severity {
                        gitspace_workspace::RiskSeverity::High => shell::Tone::Danger,
                        gitspace_workspace::RiskSeverity::Medium => shell::Tone::Warning,
                        gitspace_workspace::RiskSeverity::Low => shell::Tone::Neutral,
                    };
                    let loc = match item.line {
                        Some(ln) => format!("{}:L{ln}", item.file.display()),
                        None => item.file.display().to_string(),
                    };
                    let o_jump = owner.clone();
                    let o_note = owner.clone();
                    let f_jump = item.clone();
                    let f_note = item.clone();
                    let co_jump = expected_co.clone();
                    let co_note = expected_co.clone();
                    list = list.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .p_2p5()
                            .gap_1p5()
                            .rounded_md()
                            .border_1()
                            .border_color(t.border)
                            .bg(shell::elevated_bg(cx))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(shell::badge(item.severity.label(), tone, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(item.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(260.))
                                            .min_w_0()
                                            .truncate()
                                            .font_family(t.mono_font_family.clone())
                                            .text_size(px(11.))
                                            .text_color(t.muted_foreground)
                                            .child(loc),
                                    ),
                            )
                            .when(!item.detail.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .line_height(px(17.))
                                        .whitespace_normal()
                                        .text_color(t.foreground.opacity(0.9))
                                        .child(item.detail.clone()),
                                )
                            })
                            .when(!item.suggestion.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .line_height(px(16.))
                                        .whitespace_normal()
                                        .text_color(t.muted_foreground)
                                        .child(format!("建议：{}", item.suggestion)),
                                )
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .justify_end()
                                    .gap_1p5()
                                    .child(
                                        Button::new(SharedString::from(format!("rk-jump-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .label("定位代码")
                                            .on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                let f = f_jump.clone();
                                                let eco = co_jump.clone();
                                                let _ = o_jump.update(cx, |v, cx| {
                                                    if v.workspace_key() == expected_ws_key
                                                        && v.git.as_ref().is_some_and(|p| {
                                                            Self::same_checkout(
                                                                &p.query.checkout,
                                                                &eco,
                                                            )
                                                        })
                                                    {
                                                        v.jump_to_staged_file_line(
                                                            &f.file, f.line, w, cx,
                                                        );
                                                    }
                                                });
                                            }),
                                    )
                                    .child({
                                        let is_added = added_indices.read(cx).contains(&idx);
                                        let added_cb = added_indices.clone();
                                        Button::new(SharedString::from(format!("rk-note-{idx}")))
                                            .xsmall()
                                            .primary()
                                            .disabled(is_added)
                                            .label(if is_added {
                                                "已转批注"
                                            } else {
                                                "转为批注"
                                            })
                                            .on_click(move |_, w, cx| {
                                                added_cb.update(cx, |set, cx| {
                                                    set.insert(idx);
                                                    cx.notify();
                                                });
                                                w.refresh();
                                                let f = f_note.clone();
                                                let eco = co_note.clone();
                                                let _ = o_note.update(cx, |v, cx| {
                                                    if v.workspace_key() == expected_ws_key
                                                        && v.git.as_ref().is_some_and(|p| {
                                                            Self::same_checkout(
                                                                &p.query.checkout,
                                                                &eco,
                                                            )
                                                        })
                                                    {
                                                        v.add_annotation_from_risk_finding(
                                                            &f, w, cx,
                                                        );
                                                    }
                                                });
                                            })
                                    }),
                            ),
                    );
                }
            }
            dialog
                .w(px(740.))
                .title(title.clone())
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(shell::dialog_notice(
                            "shield-check",
                            format!(
                                "{}（仅供参考，不会自动阻止或执行提交/推送）",
                                report.summary
                            ),
                            shell::Tone::Primary,
                            cx,
                        ))
                        .child(list),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("rk-close")
                            .small()
                            .label("关闭")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
                )
        });
    }

    /// 定位到已暂存风险项对应的文件与行号（优先匹配 `Side::Index`）。
    pub(in crate::preview) fn jump_to_staged_file_line(
        &mut self,
        file: &Path,
        line_no: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_idx = self.git.as_ref().and_then(|p| {
            p.detail
                .files
                .iter()
                .position(|c| c.side == Side::Index && c.path == file)
                .or_else(|| p.detail.files.iter().position(|c| c.path == file))
        });
        let Some(idx) = target_idx else {
            self.error = Some(format!("当前列表中未找到文件 {}", file.display()));
            cx.notify();
            return;
        };
        if let Some(p) = &mut self.git
            && let Some(ln) = line_no
        {
            p.annotations.pending_jump = Some((file.display().to_string(), false, ln));
        }
        self.git_patch(idx, w, cx);
    }

    /// 将 AI 风险自检项一键转换为结构化行级 Review Note v2（先尝试读取真实暂存行上下文防止漂移孤立）。
    pub(in crate::preview) fn add_annotation_from_risk_finding(
        &mut self,
        finding: &gitspace_workspace::DiffRiskFinding,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line_no = finding.line.unwrap_or(1);
        let Some((co, in_mem_ctx)) = self.git.as_ref().map(|p| {
            let matches_loaded = p.mode == GitMode::Changes
                && p.detail
                    .row
                    .and_then(|idx| p.detail.files.get(idx))
                    .is_some_and(|c| c.side == Side::Index && c.path == finding.file);
            let ctx = matches_loaded
                .then(|| p.detail.patch.anchor_context_for_line(false, line_no))
                .flatten();
            (p.query.checkout.clone(), ctx)
        }) else {
            return;
        };
        if in_mem_ctx.is_some() {
            self.insert_annotation_from_risk_finding(co, finding.clone(), in_mem_ctx, w, cx);
            return;
        }
        let Ok(db) = self.workspace_db() else {
            self.insert_annotation_from_risk_finding(co, finding.clone(), None, w, cx);
            return;
        };
        let expected_ws_key = self.workspace_key();
        let catalog = self.session.catalog.clone();
        let co_bg = co.clone();
        let finding_bg = finding.clone();
        let file_bg = finding.file.clone();
        let task = cx.background_spawn(async move {
            LocalWorkspace::new(db, catalog)
                .read_staged_line_context(&co_bg, &file_bg, line_no)
                .ok()
                .flatten()
        });
        cx.spawn_in(w, async move |owner, cx| {
            let ctx = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() == expected_ws_key {
                        v.insert_annotation_from_risk_finding(co, finding_bg, ctx, w, cx);
                    }
                });
            });
        })
        .detach();
    }

    /// 写入带有真实暂存锚点上下文的 AI 风险批注（受管工作树同步至 `review-notes.md`）。
    pub(in crate::preview) fn insert_annotation_from_risk_finding(
        &mut self,
        expected_co: CheckoutIdentity,
        finding: gitspace_workspace::DiffRiskFinding,
        context: Option<(String, Option<String>, Option<String>)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &expected_co))
        {
            return;
        }
        let line_no = finding.line.unwrap_or(1);
        let fp = finding.file.display().to_string();
        let (line_text, context_before, context_after, snippet) = match context {
            Some((lt, cb, ca)) => {
                let sn: String = lt.trim().chars().take(160).collect();
                let sn = if sn.is_empty() {
                    finding.title.clone()
                } else {
                    sn
                };
                (lt, cb, ca, sn)
            }
            None => (String::new(), None, None, finding.title.clone()),
        };
        let body = if finding.suggestion.is_empty() {
            format!(
                "[AI自检·{}] {}\n{}",
                finding.severity.label(),
                finding.title,
                finding.detail
            )
        } else {
            format!(
                "[AI自检·{}] {}\n{}\n建议：{}",
                finding.severity.label(),
                finding.title,
                finding.detail,
                finding.suggestion
            )
        };
        let (next_items, new_local_id, sync) = if let Some(p) = &mut self.git {
            let co_rel = p.query.checkout.relative_path.display().to_string();
            let req = p.annotations.managed_req_id.clone();
            let target_change = p
                .detail
                .files
                .iter()
                .find(|c| c.side == Side::Index && c.path == finding.file)
                .cloned();
            let id = gitspace_application::review::Uuid::new_v4();
            p.annotations
                .items
                .push(gitspace_workspace::GitLineAnnotation {
                    id,
                    checkout_rel: co_rel,
                    file_path: fp.clone(),
                    side_key: "index".into(),
                    left: false,
                    line_no,
                    snippet,
                    line_text,
                    context_before,
                    context_after,
                    body: body.clone(),
                    resolved: false,
                    linked_req_id: req.clone(),
                    linked_note_id: None,
                    sync_state: if req.is_some() && target_change.is_some() {
                        gitspace_workspace::AnnotationSyncState::Pending
                    } else {
                        gitspace_workspace::AnnotationSyncState::LocalOnly
                    },
                    sync_error: None,
                    created_at: Self::now_annotation_timestamp(),
                });
            if !p.annotations.open {
                p.annotations.open = true;
                p.detail.patch.layout = None;
            }
            let sync = req
                .is_some()
                .then(|| target_change.map(|ch| (p.query.checkout.clone(), ch)))
                .flatten();
            (Some(p.annotations.items.clone()), id, sync)
        } else {
            return;
        };
        if let Some(items) = next_items
            && !self.persist_git_annotations(&items, cx)
        {
            cx.notify();
            return;
        }
        if let Some((target_co, target_ch)) = sync {
            let Ok(db) = self.workspace_db() else {
                self.receipt = Some(format!("已将「{}」转为本地行级批注", finding.title));
                cx.notify();
                return;
            };
            let expected_ws_key = self.workspace_key();
            let catalog = self.session.catalog.clone();
            let co_bg = target_co.clone();
            let task = cx.background_spawn(async move {
                let ws = LocalWorkspace::new(db, catalog);
                ws.sync_checkout_review_note(&co_bg, &target_ch, false, line_no, body)
            });
            cx.spawn_in(w, async move |owner, cx| {
                let outcome = task.await;
                let _ = cx.update(|_, cx| {
                    let _ = owner.update(cx, |v, cx| {
                        if v.workspace_key() != expected_ws_key {
                            return;
                        }
                        match outcome {
                            Ok(Some((req_id, note_id))) => {
                                let next_items = if let Some(p) = &mut v.git
                                    && Self::same_checkout(&p.query.checkout, &target_co)
                                {
                                    if let Some(slot) = p
                                        .annotations
                                        .items
                                        .iter_mut()
                                        .find(|n| n.id == new_local_id)
                                    {
                                        slot.linked_req_id = Some(req_id.clone());
                                        slot.linked_note_id = Some(note_id);
                                        slot.sync_state =
                                            gitspace_workspace::AnnotationSyncState::Synced;
                                        slot.sync_error = None;
                                    }
                                    Some(p.annotations.items.clone())
                                } else {
                                    None
                                };
                                if let Some(items) = next_items
                                    && v.persist_git_annotations(&items, cx)
                                {
                                    v.receipt = Some(format!(
                                        "批注已同步至需求 {req_id} · review-notes.md"
                                    ));
                                }
                            }
                            Ok(None) => {
                                if v.git.as_ref().is_some_and(|p| {
                                    Self::same_checkout(&p.query.checkout, &target_co)
                                }) {
                                    v.receipt = Some("已将自检项转为本地代码批注".into());
                                }
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                let diverged = msg.contains("核销凭据不符")
                                    || msg.contains("正文")
                                    || msg.contains("归属");
                                let next_items = if let Some(p) = &mut v.git
                                    && Self::same_checkout(&p.query.checkout, &target_co)
                                {
                                    if let Some(slot) = p
                                        .annotations
                                        .items
                                        .iter_mut()
                                        .find(|n| n.id == new_local_id)
                                    {
                                        slot.sync_state = if diverged {
                                            gitspace_workspace::AnnotationSyncState::Diverged
                                        } else {
                                            gitspace_workspace::AnnotationSyncState::Failed
                                        };
                                        slot.sync_error = Some(msg.clone());
                                    }
                                    Some(p.annotations.items.clone())
                                } else {
                                    None
                                };
                                let saved_ok = match next_items {
                                    Some(items) => v.persist_git_annotations(&items, cx),
                                    None => true,
                                };
                                if saved_ok {
                                    v.receipt =
                                        Some(format!("本地批注已保存；需求审阅文档未同步：{msg}"));
                                } else {
                                    v.error = Some(format!(
                                        "本地批注保存失败，需求审阅文档未同步：{msg}"
                                    ));
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        } else {
            self.receipt = Some(format!("已将「{}」转为行级批注", finding.title));
        }
        cx.notify();
    }
}

/// 批量解决文本冲突标记的模式（委托领域层 `ConflictChoice`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::preview) enum ConflictBatchMode {
    Ours,
    Theirs,
    Both,
}

/// 判断文本中是否仍包含任意 Git 冲突标记行。
pub(in crate::preview) fn has_conflict_markers(text: &str) -> bool {
    gitspace_domain::review::has_any_conflict_marker(text)
}

/// 批量按指定策略消解全部完整冲突块；未闭合的异常块原样保留以防误删。
pub(in crate::preview) fn resolve_conflict_markers(text: &str, mode: ConflictBatchMode) -> String {
    let choice = match mode {
        ConflictBatchMode::Ours => gitspace_domain::review::ConflictChoice::Ours,
        ConflictBatchMode::Theirs => gitspace_domain::review::ConflictChoice::Theirs,
        ConflictBatchMode::Both => gitspace_domain::review::ConflictChoice::Both,
    };
    gitspace_domain::review::resolve_all_conflict_hunks(text, choice)
}

/// 返回 `after_line_1based` 之后下一个冲突起点（1-based）；若到达末尾则环绕回第一处。
pub(in crate::preview) fn next_conflict_line(
    text: &str,
    after_line_1based: usize,
) -> Option<usize> {
    gitspace_domain::review::next_conflict_marker_line(text, after_line_1based)
}

/// 解析检出在已登记主仓集合中对应的配置键（优先完整物理仓键，其次同工作区内公共目录路径或非零文件号匹配）。
pub(in crate::preview) fn resolve_primary_repo_rel(
    repositories: &[CheckoutIdentity],
    co: &CheckoutIdentity,
) -> String {
    repositories
        .iter()
        .find(|r| {
            r.repo == co.repo
                || (r.repo.workspace == co.repo.workspace
                    && (r.repo.common.path == co.repo.common.path
                        || (r.repo.common.inode != 0
                            && r.repo.common.inode == co.repo.common.inode)))
        })
        .map(|r| r.relative_path.display().to_string())
        .unwrap_or_else(|| co.relative_path.display().to_string())
}
