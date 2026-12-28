//! 审阅沿用工作区串行调度。异步结果只带原仓数据，选择、滚动和确认弹窗留在窗口线程。
mod view;
use super::*;
use gitspace_application::review::{self as review, Edit, Uuid};
use gitspace_domain::{
    history::{Change, Side},
    review::{Comparison, NoteState, Position, Selection as Portion},
};
use gitspace_workspace::ReviewWatch;
use gpui_kit::component::input::Input;
use std::time::Duration;

/// 刷新失败不重复已经执行的动作。
pub(in crate::preview) struct Loaded {
    repo: String,
    review: Arc<review::Review>,
    watch: Option<ReviewWatch>,
    receipt: Option<String>,
}

/// 全量和返工比较保留同一份选区，后者只读。
pub(in crate::preview) struct Panel {
    data: Loaded,
    full: bool,
    delta: bool,
    visible: Vec<usize>,
    selected: BTreeSet<usize>,
    target: Option<usize>,
    /// 按显示列宽预计算当前可见行的最宽行长度（避免每帧遍历整份文件）。
    widest_cols: usize,
    scroll: UniformListScrollHandle,
    _timer: Task<()>,
}

/// 统计单行代码的近似显示列宽（去掉尾部换行，`\t` 计 4 列，非 ASCII 字符计 2 列，ASCII 计 1 列）。
fn display_line_columns(raw: &str) -> usize {
    raw.trim_end_matches(['\n', '\r'])
        .chars()
        .map(|ch| {
            if ch == '\t' {
                4
            } else if ch.is_ascii() {
                1
            } else {
                2
            }
        })
        .sum()
}

impl Panel {
    /// 切换文件时释放旧订阅。只要有外部事件就撤掉写入入口，主动刷新后重新审批。
    pub(super) fn new(data: Loaded, w: &mut Window, cx: &mut Context<WorkspacePreview>) -> Self {
        let timer = cx.spawn_in(w, async move |owner, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(550))
                    .await;
                let keep = cx.update(|_, cx| {
                    owner.update(cx, |v, cx| {
                        if !v.tab_active || !v.is_active_view(PrimaryView::Work) {
                            return true;
                        }
                        if let Some(p) = v.change_panel()
                            && !p.dirty()
                        {
                            if let Some(s) = v.servers.iter().find(|s| {
                                s.scope().workspace == p.data.review.task.key.workspace
                                    && s.scope().checkout == p.data.review.tree.receipt
                            }) && s.take_reply()
                            {
                                v.receipt = Some("本仓批注已有外部回应 · ⌘R 复查".into());
                                cx.notify();
                            }
                            return true;
                        }
                        false
                    })
                });
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        });
        let r = &data.review;
        let target = r.rework.as_ref().and_then(|re| {
            let Position::At(n) = re.position else {
                return None;
            };
            let note = r.comments().find(|note| note.id == re.note)?;
            let left = note.left && r.current.as_ref() == Some(&note.change);
            r.lines
                .as_ref()?
                .0
                .iter()
                .position(|row| if left { row.old } else { row.new } == Some(n))
        });
        let mut panel = Self {
            full: target.is_some() || r.current.as_ref().is_some_and(|c| c.code == '='),
            data,
            delta: false,
            target,
            visible: vec![],
            selected: BTreeSet::new(),
            widest_cols: 0,
            scroll: UniformListScrollHandle::new(),
            _timer: timer,
        };
        panel.rebuild();
        panel
    }

    /// 工作目录事件不代替保存前的二次校验。
    fn dirty(&self) -> bool {
        self.data.watch.as_ref().is_some_and(ReviewWatch::changed)
    }

    /// 保留实际行号，列表下标只用于展示。
    fn lines(&self) -> Option<&Comparison> {
        let r = &self.data.review;
        if self.delta {
            r.rework.as_ref()?.delta.as_ref()
        } else {
            r.lines.as_ref()
        }
    }

    /// 只在切换模式时计算可视行与最宽列数，不在每帧遍历整份文件。
    fn rebuild(&mut self) {
        self.visible = self
            .lines()
            .map_or_else(Vec::new, |lines| lines.visible(self.full));
        self.widest_cols = self.lines().map_or(0, |lines| {
            self.visible
                .iter()
                .filter_map(|&idx| lines.0.get(idx))
                .map(|line| display_line_columns(&line.text))
                .max()
                .unwrap_or(0)
        });
        if let Some(i) = self
            .target
            .filter(|_| !self.delta)
            .and_then(|i| self.visible.binary_search(&i).ok())
        {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        } else if !self.visible.is_empty() {
            self.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
        }
    }

    /// 显示发现的首个阻因，其余在批注侧栏内逐项列出。
    pub(super) fn status(&self) -> String {
        let r = &self.data.review;
        let hint = if self.dirty() {
            "外部文件或索引可能已改变，请刷新复审".to_string()
        } else if let Some(note) = &self.data.receipt {
            note.clone()
        } else if self.data.watch.is_none() {
            "监听不可用，操作前强制重读".to_string()
        } else {
            r.blockers()
                .into_iter()
                .next()
                .unwrap_or_else(|| "当前无审阅阻因".into())
        };
        format!(
            "{} · {} · 已核对 {}/{} · {hint}",
            r.task.key.id,
            self.data.repo,
            r.book.accepted.len(),
            r.facts.changes.len()
        )
    }
}

impl WorkspacePreview {
    /// 所有快捷键和异步通知均从活动需求取数据。
    pub(in crate::preview) fn change_panel(&self) -> Option<&Panel> {
        self.board.as_ref()?.changes.as_ref()
    }

    /// 先按任务归属重新核对，再装配视图与监听器。
    pub(in crate::preview) fn open_changes(
        &mut self,
        repo: String,
        wanted: Option<Change>,
        note: Option<Uuid>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_changes(repo, wanted, note, None, w, cx)
    }

    /// 仅确认弹窗能传递写动作。动作完成与重新读取的错误分别报告。
    fn load_changes(
        &mut self,
        repo: String,
        wanted: Option<Change>,
        note: Option<Uuid>,
        action: Option<(Arc<review::Review>, Edit)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.board.as_ref().and_then(Board::page).cloned() else {
            return;
        };
        let catalog = self.session.catalog.clone();
        self.run("复核审阅输入", None, w, cx, move |db| {
            let local = LocalWorkspace::new(db, catalog);
            let receipt = if let Some((r, edit)) = action {
                let message = format!("{} · 已回读", edit.label());
                review::confirm(&local, &r, edit)?;
                Some(message)
            } else {
                None
            };
            let review = review::open(&local, page, &repo, wanted.as_ref(), note).map_err(|e| {
                if let Some(done) = &receipt {
                    io::Error::other(format!("{done}，刷新失败，请重新读取 · {e}"))
                } else {
                    e
                }
            })?;
            let watch = local.watch_review(&review.tree).ok();
            Ok(Response::Changes(Box::new(Loaded {
                repo,
                review: Arc::new(review),
                watch,
                receipt,
            }))
            .outcome())
        })
    }

    /// 刷新不沿用原来的行号选区。
    pub(in crate::preview) fn reload_changes(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.change_panel() else { return };
        let r = &p.data.review;
        self.open_changes(
            p.data.repo.clone(),
            r.current.clone(),
            r.rework.as_ref().map(|n| n.note),
            w,
            cx,
        )
    }

    /// 选择增删行可多选，上下键只移动光标。
    fn mark_line(&mut self, i: usize, toggle: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.board.as_mut().and_then(|b| b.changes.as_mut()) else {
            return;
        };
        if p.delta || !p.visible.contains(&i) {
            return;
        }
        p.target = Some(i);
        if toggle
            && p.lines()
                .and_then(|l| l.0.get(i))
                .is_some_and(|l| l.hunk.is_some())
            && !p.selected.remove(&i)
        {
            p.selected.insert(i);
        }
        if let Ok(at) = p.visible.binary_search(&i) {
            p.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
        w.focus(&self.focus, cx);
        cx.notify()
    }

    /// 空格勾选当前行，回车只打开选区的审批预览。
    pub(super) fn navigate_changes(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.change_panel() else { return };
        if p.delta || p.visible.is_empty() {
            return;
        }
        let cursor = p.target.and_then(|i| p.visible.binary_search(&i).ok());
        let index = match key {
            "up" => cursor.unwrap_or(0).saturating_sub(1),
            "down" => cursor.map_or(0, |i| i + 1),
            "space" => cursor.unwrap_or(0),
            "enter" if !p.selected.is_empty() => {
                return self.ask_change(Edit::Stage(Portion::Lines(p.selected.clone())), w, cx);
            }
            _ => return,
        };
        if let Some(&i) = p.visible.get(index) {
            self.mark_line(i, key == "space", w, cx)
        }
    }

    /// 绑定当前凭据与选区。即使弹窗期间有人通过其他入口改动，保存也会再次验证。
    fn ask_change(&mut self, edit: Edit, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.change_panel() else { return };
        if self.busy() || p.dirty() || p.delta {
            return;
        }
        let r = p.data.review.clone();
        if let Edit::Stage(ref portion) = edit
            && let Err(e) = r.staging(portion)
        {
            self.error = Some(e.to_string());
            cx.notify();
            return;
        }
        let text =
            matches!(edit, Edit::Reject(..) | Edit::Respond(..) | Edit::Again(..)).then(|| {
                cx.new(|cx| InputState::new(w, cx).placeholder("请输入批注或回应，最多 8 KiB"))
            });
        let title = edit.label();
        let path = r
            .current
            .as_ref()
            .map_or_else(|| "本仓".to_owned(), |c| c.path.display().to_string());
        let detail = match &edit {
            Edit::Stage(Portion::Lines(items)) => {
                format!("{} 条增删行，其他内容保留原索引。", items.len())
            }
            Edit::Stage(Portion::Hunk(i)) => format!("第 {i} 个变更块。其他块保留原索引。"),
            Edit::Stage(Portion::File) => "此文件的全部变更进入索引，工作目录保留。".into(),
            Edit::Recheck => "撤销本仓过期批准，保留所有索引条目和批注。".into(),
            Edit::Resolve(_)
                if r.rework
                    .as_ref()
                    .is_some_and(|re| re.position == Position::Empty) =>
            {
                "原路径已无内容。确认并非改名或遗漏，并已复查相关文件后才可核销。".into()
            }
            Edit::Resolve(_) => "仅在人工复查后核销，相关文件仍须另行通过。".into(),
            Edit::Move(_, i) | Edit::Reject(i, _) => r
                .lines
                .as_ref()
                .and_then(|l| l.0.get(*i))
                .map_or_else(String::new, |l| {
                    format!(
                        "{} 行 {} · 将按规则保留本次前像",
                        if l.new.is_some() { "右" } else { "左" },
                        l.new.or(l.old).unwrap_or_default()
                    )
                }),
            Edit::Respond(..) => "回应后仍需人工核销。".into(),
            Edit::Again(..) => "新一轮打回使用此刻的前像，保留已有讨论。".into(),
            Edit::Accept => "仅通过当前侧的这一项，后续版本变化将要求复审。".into(),
        };
        let scope = format!(
            "{} · 第 {} 轮 · {} · {path}",
            r.task.key.id, r.task.round, p.data.repo
        );
        let err_state: Entity<Option<String>> = cx.new(|_| None);
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_alert_dialog(cx, move |d, _, cx| {
            let owner = owner.clone();
            let original = r.clone();
            let err_read = err_state.read(cx).clone();
            let err_for_click = err_state.clone();
            let mut body = v_flex()
                .w_full()
                .gap_3()
                .child(shell::dialog_kv_card(
                    &[("审阅范围", scope.clone())],
                    true,
                    cx,
                ))
                .child(shell::dialog_notice(
                    "info",
                    detail.clone(),
                    shell::Tone::Neutral,
                    cx,
                ));
            if let Some(input) = &text {
                body = body
                    .child(Input::new(input).small())
                    .when_some(err_read, |col, msg| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .whitespace_normal()
                                .child(msg),
                        )
                    });
            }
            let dialog = d.width(px(560.)).title(title).child(body);
            let input = text.clone();
            let action = edit.clone();
            let run = Button::new("changes-approve")
                .small()
                .primary()
                .label(title)
                .on_click(move |_, w, cx| {
                    let mut edit = action.clone();
                    if let Some(input) = &input {
                        let value = input.read(cx).value().to_string();
                        if value.trim().is_empty() {
                            err_for_click.update(cx, |s, cx| {
                                *s = Some("请输入批注或说明内容".into());
                                cx.notify();
                            });
                            input.read(cx).focus_handle(cx).focus(w, cx);
                            return;
                        }
                        if value.len() > 8192 {
                            err_for_click.update(cx, |s, cx| {
                                *s = Some("内容不能超过 8192 字节".into());
                                cx.notify();
                            });
                            input.read(cx).focus_handle(cx).focus(w, cx);
                            return;
                        }
                        err_for_click.update(cx, |s, cx| {
                            *s = None;
                            cx.notify();
                        });
                        match &mut edit {
                            Edit::Reject(_, v) | Edit::Respond(_, v) | Edit::Again(_, v) => {
                                *v = value
                            }
                            _ => return,
                        }
                    }
                    w.close_dialog(cx);
                    let _ = owner.update(cx, |v, cx| {
                        let Some(p) = v.change_panel() else { return };
                        if v.busy()
                            || v.ticket != ticket
                            || !Arc::ptr_eq(&original, &p.data.review)
                            || p.dirty()
                        {
                            return;
                        }
                        v.load_changes(
                            p.data.repo.clone(),
                            original.current.clone(),
                            original.rework.as_ref().map(|n| n.note),
                            Some((original.clone(), edit)),
                            w,
                            cx,
                        );
                    });
                });
            dialog.footer(
                DialogFooter::new()
                    .child(
                        Button::new("changes-cancel")
                            .small()
                            .label("取消")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(run),
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::display_line_columns;

    /// 验证 `display_line_columns` 对 ASCII、Tab、CJK 与 `\r\n` 的列宽估算。
    #[::core::prelude::v1::test]
    fn display_line_columns_handles_ascii_tabs_cjk_and_eol() {
        assert_eq!(display_line_columns(""), 0);
        assert_eq!(display_line_columns("abc\r\n"), 3);
        assert_eq!(display_line_columns("\tint x = 1;\n"), 14);
        assert_eq!(display_line_columns("// 中文注释\n"), 11);
    }
}
