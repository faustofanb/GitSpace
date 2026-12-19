//! 预览列表与详情共享一次扫描。查看、勾选和确认彼此独立。

use crate::{preview::WorkspacePreview, shell};
use gitspace_domain::{Head, Observation, Preview, RepositoryState};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        clipboard::Clipboard,
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

/// 互斥筛选只影响可见行，不改变批准范围。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Eligible,
    Selected,
    Other,
}

/// 与工作区及快照一起创建和释放，避免上一客户的搜索或焦点残留。
pub(super) struct Selection {
    pub(super) snapshot: Arc<Preview>,
    pub(super) previous: BTreeSet<PathBuf>,
    pub(super) checked: BTreeSet<PathBuf>,
    visible: Vec<usize>,
    pub(super) current: Option<usize>,
    filter: Filter,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    _events: Subscription,
}

impl Selection {
    /// 每次预览独占输入实体。首次扫描不预选根仓或任何子仓。
    pub(super) fn new(
        snapshot: Preview,
        previous: BTreeSet<PathBuf>,
        window: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("仓名、分支或工具"));
        let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
            if let Some(s) = &mut view.selection
                && s.search == source
                && matches!(event, InputEvent::Change)
            {
                s.update_filter(cx);
                cx.notify();
            }
        });
        let checked = snapshot
            .entries
            .iter()
            .filter(|row| row.repository().is_some() && previous.contains(&row.relative_path))
            .map(|row| row.relative_path.clone())
            .collect();
        let current = snapshot
            .entries
            .iter()
            .position(|r| r.repository().is_some() && !r.is_root())
            .or_else(|| {
                snapshot
                    .entries
                    .iter()
                    .position(|r| r.repository().is_some())
            });
        let mut selection = Self {
            snapshot: Arc::new(snapshot),
            previous,
            checked,
            visible: vec![],
            current,
            filter: Filter::All,
            search,
            scroll: UniformListScrollHandle::new(),
            _events: events,
        };
        selection.update_filter(cx);
        selection
    }

    /// 仅在查询、筛选、勾选改变时重算可见行，滚动时由 GPUI 只绘制视口部分。
    fn update_filter(&mut self, cx: &App) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.visible = self
            .snapshot
            .entries
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                let eligible = r.repository().is_some();
                let matched = match self.filter {
                    Filter::All => true,
                    Filter::Eligible => eligible,
                    Filter::Selected => self.checked.contains(&r.relative_path),
                    Filter::Other => !eligible,
                };
                matched
                    && (query.is_empty()
                        || format!(
                            "{} {} {} {}",
                            r.relative_path.display(),
                            kind(r),
                            reference(r),
                            tools(r)
                        )
                        .to_lowercase()
                        .contains(&query))
            })
            .map(|(i, _)| i)
            .collect();
        if !self.current.is_some_and(|i| self.visible.contains(&i)) {
            self.current = self.visible.first().copied();
        }
        if let Some(position) = self.visible.iter().position(|i| Some(*i) == self.current) {
            self.scroll
                .scroll_to_item(position, ScrollStrategy::Nearest);
        }
    }

    /// 人工确认前只在内存中改变勾选。
    fn toggle(&mut self, index: usize, cx: &App) {
        let Some(row) = self.snapshot.entries.get(index) else {
            return;
        };
        if row.repository().is_none() {
            return;
        }
        if !self.checked.remove(&row.relative_path) {
            self.checked.insert(row.relative_path.clone());
        }
        self.current = Some(index);
        if self.filter == Filter::Selected {
            self.update_filter(cx);
        }
    }

    /// 底部说明选中范围，缺失旧仓的移出数量必须可见。
    pub(super) fn status(&self) -> String {
        let removed = self.previous.difference(&self.checked).count();
        let suffix = if removed == 0 {
            "↑ ↓ 查看   ·   空格勾选   ·   ⌘F 搜索".into()
        } else {
            format!("保存将移出 {removed} 项原登记，请核对缺失目录")
        };
        format!(
            "只读预览   ·   {} 个独立仓   ·   已勾选 {}   ·   {suffix}",
            self.snapshot.independent_count(),
            self.checked.len()
        )
    }
}

impl WorkspacePreview {
    /// 搜索仅限当前预览，关闭后不保存关键词。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selection) = &self.selection {
            selection.search.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// 光标移动只改变详情。空格明确勾选，不允许键盘直接确认登记。
    pub(super) fn navigate(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(selection) = &mut self.selection else {
            return;
        };
        let Some(position) = selection
            .visible
            .iter()
            .position(|i| Some(*i) == selection.current)
        else {
            return;
        };
        let next = match key {
            "up" => position.saturating_sub(1),
            "down" => (position + 1).min(selection.visible.len() - 1),
            "space" => {
                selection.toggle(selection.visible[position], cx);
                cx.notify();
                return;
            }
            "enter" => {
                self.pinned = Some(true);
                cx.notify();
                return;
            }
            _ => return,
        };
        selection.current = Some(selection.visible[next]);
        selection
            .scroll
            .scroll_to_item(next, ScrollStrategy::Nearest);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 同一虚拟列表跨详情收放保持滚动和行选择。窄屏先收详情，再精简低频列。
    pub(super) fn repositories(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(selection) = &self.selection else {
            return div().into_any_element();
        };
        let docked = self.docked(window);
        let compact = window.viewport_size().width < px(if docked { 1130. } else { 860. });
        let mut controls = shell::toolbar(cx)
            .child(div().font_weight(FontWeight::SEMIBOLD).child("仓库"))
            .child(
                div().flex_1().min_w(px(105.)).max_w(px(300.)).child(
                    Input::new(&selection.search)
                        .small()
                        .prefix(shell::icon("search"))
                        .cleanable(true),
                ),
            );
        for (id, label, filter) in [
            ("all", "全部", Filter::All),
            ("eligible", "可登记", Filter::Eligible),
            ("checked", "已选", Filter::Selected),
            ("other", "其他", Filter::Other),
        ] {
            if compact && filter == Filter::Other && selection.filter != Filter::Other {
                continue;
            }
            controls = controls.child(
                shell::pill(id, label.into(), selection.filter == filter).on_click(cx.listener(
                    move |view, _, window, cx| {
                        if let Some(s) = &mut view.selection {
                            s.filter = filter;
                            s.update_filter(cx);
                            window.focus(&view.focus, cx);
                            cx.notify();
                        }
                    },
                )),
            );
        }
        controls = controls
            .child(div().flex_1().min_w_0())
            .child(
                shell::tool("repeat", "refresh-cw", "重新扫描并恢复已保存的勾选   ⌘R")
                    .disabled(self.busy())
                    .on_click(cx.listener(|view, _, window, cx| view.refresh(window, cx))),
            )
            .child(
                Button::new("register")
                    .small()
                    .primary()
                    .label(format!("登记 {}", selection.checked.len()))
                    .disabled(self.busy() || selection.checked.is_empty())
                    .tooltip(if selection.checked.is_empty() {
                        "请先勾选独立仓库"
                    } else {
                        "先核对清单，确认后才会写入"
                    })
                    .on_click(cx.listener(|view, _, window, cx| view.prepare(window, cx))),
            );
        let count = selection.visible.len();
        let list = uniform_list(
            "repo-list",
            count,
            cx.processor(move |view, range: std::ops::Range<usize>, window, cx| {
                let focused = view.focus.is_focused(window);
                range
                    .filter_map(|position| view.repository_row(position, focused, compact, cx))
                    .collect()
            }),
        )
        .track_scroll(&selection.scroll)
        .flex_1()
        .min_h_0()
        .mx_1();
        let mut panel = shell::panel(cx)
            .flex_1()
            .child(controls)
            .child(columns(compact, cx));
        panel = if count == 0 {
            panel.child(shell::empty(
                "file-search",
                "没有匹配项",
                "请更改筛选或搜索词。",
                cx,
            ))
        } else {
            panel.child(list)
        };
        let mut body = h_flex().flex_1().h_full().min_w_0().gap_2().child(panel);
        if docked {
            let width = if compact { 274. } else { 340. };
            let mut details = shell::panel(cx)
                .w(px(width))
                .flex_shrink_0()
                .child(shell::toolbar(cx).child(shell::title("仓库详情")));
            if let Some(index) = selection.current {
                details = details.child(evidence(&selection.snapshot, index, self.busy(), cx));
            } else {
                details = details.child(shell::empty(
                    "file-text",
                    "未选中目录",
                    "选择一行可查看证据。",
                    cx,
                ));
            }
            body = body.child(details);
        }
        body.into_any_element()
    }

    /// 勾选框只控制登记范围，行点击只聚焦详情。其他行不伪装成可选仓。
    fn repository_row(
        &self,
        position: usize,
        focused: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let s = self.selection.as_ref()?;
        let index = *s.visible.get(position)?;
        let row = s.snapshot.entries.get(index)?;
        let selected = s.current == Some(index);
        let mut content = shell::row(("candidate", index), selected, selected && focused, cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                if let Some(s) = &mut view.selection {
                    s.current = Some(index);
                }
                if !view.docked(window) {
                    view.pinned = Some(true);
                }
                window.focus(&view.focus, cx);
                cx.notify();
            }));
        let path = row.relative_path.display().to_string();
        let mut check = div().w(px(20.)).flex_shrink_0();
        if row.repository().is_some() {
            check = check.child(
                Checkbox::new(("select", index))
                    .small()
                    .accessibility_label(format!("登记 {path}"))
                    .checked(s.checked.contains(&row.relative_path))
                    .disabled(self.busy())
                    .on_change(cx.listener(move |view, _, _, cx| {
                        if !view.busy()
                            && let Some(s) = &mut view.selection
                        {
                            s.toggle(index, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    })),
            );
        }
        let muted = cx.theme().muted_foreground;
        content = content
            .child(check)
            .child(shell::text(("path", index), path))
            .child(
                div()
                    .w(px(76.))
                    .text_xs()
                    .text_color(if matches!(row.state, RepositoryState::Unavailable(_)) {
                        cx.theme().danger
                    } else {
                        muted
                    })
                    .child(kind(row)),
            )
            .child(shell::text(("ref", index), reference(row)).text_color(muted));
        if !compact {
            let occupied = row
                .repository()
                .map(|r| r.occupied.len())
                .unwrap_or_default();
            content = content
                .child(shell::text(("tools", index), tools(row)))
                .child(div().w(px(48.)).text_right().text_color(muted).child(
                    if row.repository().is_some() {
                        occupied.to_string()
                    } else {
                        "—".into()
                    },
                ));
        }
        Some(content.into_any_element())
    }
}

/// 标题和数据行共用列宽，窄屏把次要字段让给详情。
fn columns(compact: bool, cx: &App) -> Div {
    h_flex()
        .h(px(28.))
        .mx_1()
        .px_2()
        .gap_2()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(div().w(px(20.)))
        .child(div().flex_1().child("相对路径"))
        .child(div().w(px(76.)).child("类型"))
        .child(div().flex_1().child("当前引用"))
        .when(!compact, |r| {
            r.child(div().flex_1().child("工具候选"))
                .child(div().w(px(48.)).text_right().child("占用"))
        })
}

/// 明确根仓和工作树都不按目录名隐式授权。
fn kind(row: &Observation) -> &'static str {
    match &row.state {
        RepositoryState::Independent(_) if row.is_root() => "聚合根仓",
        RepositoryState::Independent(_) => "独立子仓",
        RepositoryState::Directory if row.is_root() => "客户目录",
        RepositoryState::Directory => "普通目录",
        RepositoryState::Linked(_) => "工作树",
        RepositoryState::Indirect => "间接标记",
        RepositoryState::Duplicate(_) => "重复仓",
        RepositoryState::Unavailable(_) => "未核实",
    }
}

/// 游离引用明确展示完整对象名，截断只发生在布局层。
pub(crate) fn head(value: &Head) -> String {
    match value {
        Head::Branch(name) => name.clone(),
        Head::Detached(oid) => format!("游离 · {oid}"),
    }
}

/// 缺少引用和无法读取分别标注。
fn reference(row: &Observation) -> String {
    match &row.state {
        RepositoryState::Independent(repo) => head(&repo.head),
        RepositoryState::Linked(tree) => tree
            .head
            .as_ref()
            .map(head)
            .unwrap_or_else(|| "引用未知".into()),
        RepositoryState::Unavailable(error) => error.clone(),
        _ => "—".into(),
    }
}

/// 仅从本次解析结果取得工具，界面不重复推断。
fn tools(row: &Observation) -> String {
    row.repository()
        .map(|repo| repo.evidence.tools())
        .unwrap_or_else(|| "—".into())
}

/// 详情列出可复制的 Git 实况、已知占用、匹配条件与逐字段覆盖链。
fn evidence(
    snapshot: &Preview,
    index: usize,
    busy: bool,
    cx: &Context<WorkspacePreview>,
) -> AnyElement {
    let row = &snapshot.entries[index];
    let mut fields = Vec::new();
    let mut sources = Vec::new();
    let path = snapshot.root.path.join(&row.relative_path);
    fields.push((kind(row).to_owned(), path.display().to_string()));
    match &row.state {
        RepositoryState::Independent(repo) => {
            fields.push(("当前引用".into(), reference(row)));
            fields.push((
                "HEAD".into(),
                repo.oid.clone().unwrap_or_else(|| "尚无提交".into()),
            ));
            fields.push((
                "Git common dir".into(),
                repo.common.path.display().to_string(),
            ));
            fields.push(("Git dir".into(), repo.git_dir.display().to_string()));
            fields.push((
                "本地远端名称".into(),
                if repo.remotes.is_empty() {
                    "未配置".into()
                } else {
                    repo.remotes.join("、")
                },
            ));
            if repo.occupied.is_empty() {
                fields.push(("其他工作树".into(), "未发现注册占用".into()));
            }
            for tree in &repo.occupied {
                let mut label = "占用".to_owned();
                if tree.locked {
                    label.push_str(" · 已锁定");
                }
                if tree.prunable {
                    label.push_str(" · 注册待核");
                }
                let branch = tree
                    .head
                    .as_ref()
                    .map(head)
                    .unwrap_or_else(|| "引用未知".into());
                fields.push((label, branch));
                fields.push(("挂载路径 · 只读".into(), tree.path.display().to_string()));
            }
            let info = &repo.evidence;
            fields.push((
                "推荐预设".into(),
                format!("通用 · v{}", snapshot.config.schema_version),
            ));
            fields.push(("工具候选 · 未执行".into(), info.tools()));
            for feature in &info.features {
                fields.push(("识别依据".into(), feature.clone()));
            }
            for warning in &info.warnings {
                fields.push(("待核对".into(), warning.clone()));
            }
            if info.rules.is_empty() {
                fields.push(("规则来源".into(), "未发现白名单规则文件".into()));
            }
            for (i, source) in info.rules.iter().enumerate() {
                let path = snapshot.root.path.join(&source.path).display().to_string();
                let scope = if source.path.components().count() == 1 {
                    "客户根"
                } else {
                    "本仓"
                };
                let file = source
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                let open =
                    Button::new(("rule", i))
                        .small()
                        .ghost()
                        .disabled(busy)
                        .icon(shell::icon("file-text"))
                        .label(format!("{scope} · {file}"))
                        .tooltip(format!("查看规则原文   {path}"))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.show_rule(index, i, window, cx)
                        }));
                sources.push(
                    h_flex()
                        .px_2()
                        .gap_1()
                        .child(open)
                        .child(div().flex_1())
                        .child(
                            Clipboard::new(("copy-rule", i))
                                .value(path)
                                .tooltip("复制规则路径"),
                        ),
                );
            }
            let mut resolved = info.fields.clone();
            resolved.insert("scan.exclude".into(), snapshot.config.exclusions());
            for (key, field) in resolved {
                let final_value = if let Some(error) = field.conflict {
                    error
                } else if field.disabled {
                    "已禁用".into()
                } else if field.values.is_empty() {
                    "已清空".into()
                } else {
                    field.values.join("、")
                };
                fields.push((format!("{key} · 生效"), final_value));
                for trace in field.trace {
                    fields.push(("来源".into(), trace));
                }
            }
        }
        RepositoryState::Linked(_) => fields.push(("Git 注册占用 · 不接管".into(), reference(row))),
        RepositoryState::Indirect => fields.push((
            "无法登记".into(),
            "可能为其他仓的工作树或子模块，不跟随指针。".into(),
        )),
        RepositoryState::Directory => {
            fields.push(("未发现独立仓".into(), "此目录没有 Git 标记。".into()))
        }
        RepositoryState::Duplicate(original) => {
            fields.push(("公共目录已出现".into(), original.display().to_string()))
        }
        RepositoryState::Unavailable(reason) => fields.push(("无法登记".into(), reason.clone())),
    }
    v_flex()
        .id(("evidence", index))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py_1()
        .when(!sources.is_empty(), |list| {
            list.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("规则来源 · 点击查看原文"),
            )
        })
        .children(sources)
        .children(
            fields
                .into_iter()
                .enumerate()
                .map(|(i, (label, value))| shell::field(i, &label, value, cx)),
        )
        .into_any_element()
}
