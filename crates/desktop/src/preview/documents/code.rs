//! 只读列举已准备的任务树。每个标签据有自己的原文、光标、滚动和冲突状态。
use super::*;
use editing::{Buffer, EditorPort, File, Scope, SourceDraft};
use gitspace_domain::editor::{Node, merge, preserve, visible};
use gpui_kit::component::input::Input;

/// 后台只返回与本次请求对应的内容。
pub(in crate::preview) enum Reply {
    Tree(Box<Scope>, BTreeSet<PathBuf>),
    Open(File),
    Saved(File),
    Conflict(Conflict),
}

/// 标签不会因切换目录筛选而丢失本地编辑。
struct Tab {
    file: File,
    input: Entity<EditorState>,
    conflict: Option<Conflict>,
    dirty: bool,
    _watch: Subscription,
}

/// 文件目录和当前标签只活在一个确定的任务树内。
pub(in crate::preview) struct Pane {
    pub(super) scope: Scope,
    paths: BTreeSet<PathBuf>,
    expanded: BTreeSet<PathBuf>,
    rows: Vec<Node>,
    filter: Entity<InputState>,
    _search: Subscription,
    tabs: Vec<Tab>,
    current: usize,
}
impl Pane {
    /// 重新打开时仍用原过滤器，当前标签所在目录自动展开。
    pub(super) fn new(
        scope: Scope,
        paths: BTreeSet<PathBuf>,
        filter: String,
        w: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> Self {
        let expanded = BTreeSet::new();
        let rows = visible(&paths, &expanded, &filter);
        let filter = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("筛选树内路径")
                .default_value(filter)
        });
        let search = cx.subscribe(&filter, |view, src, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(p) = view.pane_mut()
                && p.filter == src
            {
                p.refresh(cx);
                cx.notify();
            }
        });
        Self {
            scope,
            paths,
            expanded,
            rows,
            filter,
            _search: search,
            tabs: vec![],
            current: 0,
        }
    }

    /// 目录折叠不改变标签顺序。
    fn refresh(&mut self, cx: &App) {
        self.rows = visible(&self.paths, &self.expanded, &self.filter.read(cx).value());
    }

    /// 通过收据复核后，打开版仍然取草稿原始字节，防止覆盖离线修改。
    pub(super) fn add(
        &mut self,
        mut file: File,
        draft: Option<&Buffer>,
        w: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) {
        let mut conflict = None;
        let mut local = file.raw.replace("\r\n", "\n");
        if let Some(b) = draft {
            local = b.local.clone();
            if file.raw.as_ref() != b.opened {
                conflict = Some(Conflict {
                    opened: b.opened.clone().into(),
                    local: local.clone().into(),
                    disk: Some(file.raw.clone()),
                });
                file.raw = b.opened.clone().into();
            }
        }
        let dirty = local != file.raw.replace("\r\n", "\n");
        let input = cx.new(|cx| {
            EditorState::new(w, cx)
                .line_number(true)
                .soft_wrap(false)
                .searchable(true)
                .default_value(local)
        });
        if let Some(b) = draft {
            input.update(cx, |s, cx| {
                s.set_selections(b.selections.clone(), cx);
                s.set_scroll_offset(point(px(0.), px(b.scroll as f32)), cx);
            });
        }
        let watch = cx.subscribe(&input, |view, src, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(tab) = view
                    .pane_mut()
                    .and_then(|p| p.tabs.iter_mut().find(|t| t.input == src))
            {
                tab.dirty =
                    tab.input.read(cx).value().as_ref() != tab.file.raw.replace("\r\n", "\n");
                cx.notify();
            }
        });
        self.expanded
            .extend(file.path.ancestors().skip(1).map(Path::to_path_buf));
        self.refresh(cx);
        self.current = self.tabs.len();
        self.tabs.push(Tab {
            file,
            input,
            conflict,
            dirty,
            _watch: watch,
        });
    }

    /// 标签不存在时回到筛选器。
    pub(super) fn select(&mut self, i: usize, w: &mut Window, cx: &mut App) {
        if let Some(t) = self.tabs.get(i) {
            self.current = i;
            t.input.read(cx).focus_handle(cx).focus(w, cx)
        }
    }

    /// 在当前树中查找。
    pub(super) fn focus(&self, w: &mut Window, cx: &mut App) {
        self.filter.read(cx).focus_handle(cx).focus(w, cx)
    }

    /// 完整树位置可区分同一路径的多个轮次。
    pub(super) fn status(&self) -> String {
        let file = self
            .tabs
            .get(self.current)
            .map(|t| t.file.path.display().to_string())
            .unwrap_or_default();
        format!(
            "{} · {} · {}   {file}",
            self.scope.page.document.key.id,
            self.scope.tree.branch,
            self.scope.tree.checkout.relative_path.display()
        )
    }

    /// 原文和本地版分开保存，避免恢复时丢失比较基准。
    pub(super) fn snapshot(&self, cx: &App) -> Option<SourceDraft> {
        if self.tabs.is_empty() {
            return None;
        }
        let tabs = self
            .tabs
            .iter()
            .map(|tab| {
                let s = tab.input.read(cx);
                Buffer {
                    path: tab.file.path.clone(),
                    opened: tab.file.raw.to_string(),
                    local: s.value().to_string(),
                    selections: s.selections(),
                    scroll: f32::from(s.scroll_offset().y).round() as i64,
                }
            })
            .collect();
        Some(SourceDraft {
            key: self.scope.page.document.key.clone(),
            round: self.scope.page.document.round?,
            repo: self.scope.repo.clone(),
            receipt: self.scope.tree.receipt,
            tabs,
            current: self.current,
            filter: self.filter.read(cx).value().to_string(),
        })
    }
}
impl WorkspacePreview {
    /// 只返回此窗口实际打开的源码分屏。
    fn pane_mut(&mut self) -> Option<&mut Pane> {
        self.desk.as_mut()?.code.as_mut()
    }

    /// 直接从需求选定仓打开，拒绝从工作区自行拼接检出路径。
    pub(super) fn open_code(&mut self, repo: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.editing() {
            return;
        }
        let Some(page) = self.desk.as_ref().and_then(Desk::page).cloned() else {
            return;
        };
        let catalog = self.session.catalog.clone();
        self.run("核对任务树与源码目录", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db, catalog);
            let scope = editing::scope(&port, page, &repo)?;
            let paths = port.paths(&scope)?;
            Ok(Response::Code(Box::new(Reply::Tree(Box::new(scope), paths))).outcome())
        });
    }

    /// 合并后台结果时仅更新本次文件，其他标签按原顺序留存。
    pub(super) fn show_code(&mut self, result: Reply, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.desk else { return };
        match result {
            Reply::Tree(scope, paths) => {
                d.code = Some(Pane::new(*scope, paths, String::new(), w, cx))
            }
            Reply::Open(file) => {
                if let Some(p) = &mut d.code {
                    p.add(file, None, w, cx);
                    p.select(p.current, w, cx)
                }
            }
            Reply::Saved(file) => {
                if let Some(t) = d
                    .code
                    .as_mut()
                    .and_then(|p| p.tabs.iter_mut().find(|t| t.file.path == file.path))
                {
                    t.file = file;
                    t.conflict = None;
                    t.dirty = t.input.read(cx).value().as_ref() != t.file.raw.replace("\r\n", "\n");
                }
            }
            Reply::Conflict(c) => {
                if let Some(t) = d.code.as_mut().and_then(|p| p.tabs.get_mut(p.current)) {
                    Self::show_versions(&c, w, cx);
                    t.conflict = Some(c);
                }
            }
        }
        cx.notify();
    }

    /// 逻辑树展开不触盘。只有点到具体文件才在后台读取内容。
    fn select_node(&mut self, n: Node, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(p) = self.pane_mut() else { return };
        if n.folder {
            if !p.expanded.remove(&n.path) {
                p.expanded.insert(n.path);
            }
            p.refresh(cx);
        } else if let Some(i) = p.tabs.iter().position(|t| t.file.path == n.path) {
            p.select(i, w, cx);
        } else if p.tabs.len() >= 12 {
            self.error = Some("当前分屏已有 12 个标签，请先关闭已保存的文件".into());
        } else {
            let scope = p.scope.clone();
            let catalog = self.session.catalog.clone();
            self.run("打开任务树文件", None, w, cx, move |db| {
                let file = LocalWorkspace::new(db, catalog).file(&scope, &n.path)?;
                Ok(Response::Code(Box::new(Reply::Open(file))).outcome())
            });
        }
        cx.notify();
    }

    /// 文件保存不顺带暂存，也不执行仓库脚本。
    fn save_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pane_mut() else { return };
        let Some(tab) = p.tabs.get(p.current) else {
            return;
        };
        let (scope, file, text) = (
            p.scope.clone(),
            tab.file.clone(),
            tab.input.read(cx).value().to_string(),
        );
        let catalog = self.session.catalog.clone();
        self.run("核对原文件并保存", None, w, cx, move |db| {
            let reply = match editing::save(&LocalWorkspace::new(db, catalog), &scope, &file, &text)
            {
                Ok(v) => Reply::Saved(v),
                Err(SaveError::Conflict(c)) => Reply::Conflict(c),
                Err(SaveError::Refused(e)) => return Err(e),
            };
            Ok(Response::Code(Box::new(reply)).outcome())
        });
    }

    /// 当前编辑可能在冲突弹框后再次变化，以当前缓冲生成新建议。
    fn merge_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.pane_mut().and_then(|p| p.tabs.get_mut(p.current)) else {
            return;
        };
        let Some(disk) = t.conflict.as_ref().and_then(|c| c.disk.clone()) else {
            return;
        };
        let local = match preserve(&t.file.raw, &t.input.read(cx).value()) {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let text = merge(&t.file.raw, &local, &disk);
        t.dirty = text != disk.as_ref();
        t.file.raw = disk;
        t.conflict = None;
        t.input
            .update(cx, |s, cx| s.set_value(text.replace("\r\n", "\n"), w, cx));
        cx.notify();
    }
}

impl WorkspacePreview {
    /// 放弃源码修改需要明确确认，标签关闭不影响旁侧 Markdown。
    fn close_tab(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(p) = self.pane_mut() else { return };
        let Some(t) = p.tabs.get(p.current) else {
            return;
        };
        let id = t.input.clone();
        if !t.dirty {
            self.drop_tab(&id, cx);
            return;
        }
        let owner = cx.weak_entity();
        let message = t.file.path.display().to_string();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (owner, id) = (owner.clone(), id.clone());
            dialog
                .title("放弃此文件的未保存修改？")
                .description(message.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("keep-tab")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("drop-tab")
                                .small()
                                .label("放弃并关闭")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |view, cx| view.drop_tab(&id, cx));
                                }),
                        ),
                )
        });
    }

    /// 依据原实体关闭，不按可能变化的下标。
    fn drop_tab(&mut self, id: &Entity<EditorState>, cx: &mut Context<Self>) {
        if let Some(p) = self.pane_mut() {
            p.tabs.retain(|t| t.input != *id);
            p.current = p.current.min(p.tabs.len().saturating_sub(1));
            cx.notify();
        }
    }

    /// 文件树用虚拟行，展开、目录名称与文件路径分开处理。
    pub(super) fn code_tree(&self, p: &Pane, cx: &Context<Self>) -> Div {
        shell::panel(cx)
            .w(px(218.))
            .flex_shrink_0()
            .child(
                shell::toolbar(cx)
                    .child(shell::title(p.scope.repo.clone()))
                    .child(
                        Button::new("close-tree")
                            .small()
                            .ghost()
                            .label("返回文档")
                            .disabled(self.busy() || !p.tabs.is_empty())
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = &mut v.desk
                                    && d.code.as_ref().is_some_and(|p| p.tabs.is_empty())
                                {
                                    d.code = None;
                                    cx.notify()
                                }
                            })),
                    ),
            )
            .child(
                div().p_2().child(
                    Input::new(&p.filter)
                        .small()
                        .cleanable(true)
                        .disabled(self.busy()),
                ),
            )
            .child(
                uniform_list(
                    "source-tree",
                    p.rows.len(),
                    cx.processor(|view, range: std::ops::Range<usize>, _, cx| {
                        let Some(p) = view.desk.as_ref().and_then(|d| d.code.as_ref()) else {
                            return vec![];
                        };
                        range
                            .filter_map(|i| {
                                let n = p.rows.get(i)?.clone();
                                let selected =
                                    p.tabs.get(p.current).is_some_and(|t| t.file.path == n.path);
                                let glyph = if !n.folder {
                                    "file-text"
                                } else if p.expanded.contains(&n.path)
                                    || !p.filter.read(cx).value().is_empty()
                                {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                };
                                let label = n.path.file_name()?.to_string_lossy().to_string();
                                Some(
                                    shell::row(("source", i), selected, false, cx)
                                        .pl(px(6.
                                            + (n.path.components().count() - 1).min(6) as f32
                                                * 12.))
                                        .child(shell::icon(glyph))
                                        .child(shell::text(("source-label", i), label))
                                        .on_click(cx.listener(move |view, _, w, cx| {
                                            view.select_node(n.clone(), w, cx)
                                        })),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .child(self.draft_bar(cx))
    }

    /// 只读原因与活动文件并列。多文件切换不重建编辑器。
    pub(super) fn code_panel(&self, p: &Pane, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let panel = shell::panel(cx).flex_1().min_w_0();
        let Some(tab) = p.tabs.get(p.current) else {
            return panel.child(shell::empty(
                "file-text",
                "选择源码",
                "仅当前任务树的普通 UTF-8 文件可编辑。",
                cx,
            ));
        };
        let mut titles = h_flex()
            .id("file-tabs")
            .overflow_x_scroll()
            .flex_shrink_0()
            .gap_1()
            .p_1();
        for (i, t) in p.tabs.iter().enumerate() {
            let name = t
                .file
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            titles = titles.child(
                Button::new(("source-tab", i))
                    .small()
                    .ghost()
                    .when(i == p.current, |b| b.outline())
                    .label(format!("{}{name}", if t.dirty { "• " } else { "" }))
                    .disabled(busy)
                    .tooltip(t.file.path.display().to_string())
                    .on_click(cx.listener(move |view, _, w, cx| {
                        if let Some(p) = view.pane_mut() {
                            p.select(i, w, cx);
                            cx.notify()
                        }
                    })),
            );
        }
        let reason = tab.file.blocked.as_ref();
        panel
            .child(titles)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(tab.file.path.display().to_string()))
                    .when(tab.conflict.is_some(), |bar| {
                        bar.child(
                            Button::new("show-conflict")
                                .small()
                                .ghost()
                                .label("三版")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if let Some(c) = v
                                        .pane_mut()
                                        .and_then(|p| p.tabs.get(p.current))
                                        .and_then(|t| t.conflict.as_ref())
                                    {
                                        Self::show_versions(c, w, cx)
                                    }
                                })),
                        )
                        .child(
                            Button::new("merge-file")
                                .small()
                                .outline()
                                .label("合并建议")
                                .disabled(busy)
                                .on_click(cx.listener(|v, _, w, cx| v.merge_file(w, cx))),
                        )
                    })
                    .child(
                        Button::new("save-source")
                            .small()
                            .primary()
                            .label("保存")
                            .disabled(
                                busy || reason.is_some() || !tab.dirty || tab.conflict.is_some(),
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.save_file(w, cx))),
                    )
                    .child(
                        shell::tool("close-source", "x", "关闭当前标签")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.close_tab(w, cx))),
                    ),
            )
            .when_some(reason, |panel, text| {
                panel.child(shell::feedback(text.clone(), false, cx))
            })
            .child(
                div().flex_1().min_h_0().child(
                    CodeEditor::new(&tab.input)
                        .h(relative(1.))
                        .readonly(reason.is_some())
                        .disabled(busy),
                ),
            )
    }
}
