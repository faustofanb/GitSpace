//! 本区文档会话。监听、检索和编辑器与视图同寿命，所有磁盘操作都在后台。

mod code;
mod drafts;
mod markdown;
mod markup;
pub(in crate::preview) mod view;
pub(in crate::preview) use markdown::render_markdown_preview;

use super::*;
use gitspace_application::{
    documents::{Conflict, DocumentStore, Page, SaveError, create_document, save_raw},
    editor::{self as editing, Drafts},
    policy::{PolicyStore, Source},
};
use gitspace_domain::{
    discovery::Evidence,
    documents::{Changes, Draft, Kind, strip_project_prefix},
    trees::{SlugStyle, resolve_slug, slug_policy},
};
use gitspace_workspace::{DocumentWatch, LocalVault, Shelf, VaultPlan, VaultStatus};
use gpui_kit::component::{
    input::{Editor as CodeEditor, EditorState, InputEvent, InputState, TextareaState},
    resizable::{ResizableState, h_resizable, resizable_panel},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

/// 文档侧栏目录树的虚拟化扁平行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DocTreeRow {
    /// 可折叠分组或目录节点。
    Dir {
        key: String,
        name: String,
        depth: usize,
        count: usize,
        folded: bool,
        root_kind: Option<Kind>,
    },
    /// 具体文档叶子节点。
    Doc { id: String, depth: usize },
}

/// 递归构建目录树用的内部节点。
#[derive(Default)]
struct DocNode {
    dirs: BTreeMap<String, DocNode>,
    files: Vec<(PathBuf, String)>,
}

impl DocNode {
    fn count(&self) -> usize {
        self.files.len() + self.dirs.values().map(DocNode::count).sum::<usize>()
    }

    fn is_hoistable_req(&self, name: &str, pages: &BTreeMap<String, Arc<Page>>) -> bool {
        self.dirs.is_empty()
            && self.files.len() == 1
            && name.contains("__")
            && pages
                .get(&self.files[0].1)
                .is_some_and(|p| p.document.kind == Kind::Requirement)
    }

    fn flatten(
        &self,
        prefix: &str,
        depth: usize,
        pages: &BTreeMap<String, Arc<Page>>,
        folded: &BTreeSet<String>,
        searching: bool,
        out: &mut Vec<DocTreeRow>,
    ) {
        let mut hoisted: Vec<(PathBuf, String)> = Vec::new();
        let is_year = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit());
        let is_month = |s: &str| {
            s.len() == 2
                && s.bytes().all(|b| b.is_ascii_digit())
                && matches!(s.parse::<u8>(), Ok(1..=12))
        };
        let mut dir_names: Vec<&String> = self.dirs.keys().collect();
        dir_names.sort_by(|a, b| match (is_year(a), is_year(b)) {
            (true, true) => b.cmp(a),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => match (is_month(a), is_month(b)) {
                (true, true) => b.cmp(a),
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                (false, false) => a.cmp(b),
            },
        });
        for name in dir_names {
            let Some(child) = self.dirs.get(name) else {
                continue;
            };
            if child.is_hoistable_req(name, pages) {
                hoisted.extend(child.files.iter().cloned());
                continue;
            }
            // 单链空目录自动合并（Compact Folders），但避免吞并可提升的原生需求目录。
            let mut compact_name = name.clone();
            let mut node = child;
            while node.files.is_empty() && node.dirs.len() == 1 {
                let Some((sub_name, sub_node)) = node.dirs.iter().next() else {
                    break;
                };
                if sub_node.is_hoistable_req(sub_name, pages) {
                    break;
                }
                compact_name.push('/');
                compact_name.push_str(sub_name);
                node = sub_node;
            }
            let key = format!("{prefix}/{compact_name}");
            let is_folded = !searching && folded.contains(&key);
            out.push(DocTreeRow::Dir {
                key: key.clone(),
                name: compact_name,
                depth,
                count: node.count(),
                folded: is_folded,
                root_kind: None,
            });
            if !is_folded {
                node.flatten(&key, depth + 1, pages, folded, searching, out);
            }
        }
        let mut files: Vec<&(PathBuf, String)> = self.files.iter().chain(hoisted.iter()).collect();
        files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, id) in files {
            out.push(DocTreeRow::Doc {
                id: id.clone(),
                depth,
            });
        }
    }
}

/// 将可见文档集合按目录树或平铺模式投影为 `uniform_list` 所需的扁平行列表。
pub(super) fn build_doc_tree(
    visible: &[String],
    pages: &BTreeMap<String, Arc<Page>>,
    vault_name: &str,
    tree_mode: bool,
    folded: &BTreeSet<String>,
    searching: bool,
) -> Vec<DocTreeRow> {
    if !tree_mode {
        let mut items: Vec<(&Path, &String)> = visible
            .iter()
            .filter_map(|id| pages.get(id).map(|p| (p.path.as_path(), id)))
            .collect();
        items.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
        return items
            .into_iter()
            .map(|(_, id)| DocTreeRow::Doc {
                id: id.clone(),
                depth: 0,
            })
            .collect();
    }
    let mut project_root = DocNode::default();
    let mut vault_root = DocNode::default();
    for id in visible {
        let Some(page) = pages.get(id) else {
            continue;
        };
        let (target, rel) = if page.document.kind == Kind::Project {
            (
                &mut project_root,
                strip_project_prefix(&page.path).unwrap_or(&page.path),
            )
        } else {
            (&mut vault_root, page.path.as_path())
        };
        let mut cursor = target;
        if let Some(parent) = rel.parent() {
            for part in parent.components() {
                let seg = part.as_os_str().to_string_lossy().into_owned();
                if !seg.is_empty() && seg != "." {
                    cursor = cursor.dirs.entry(seg).or_default();
                }
            }
        }
        cursor.files.push((rel.to_path_buf(), id.clone()));
    }
    let mut out = Vec::new();
    let project_count = project_root.count();
    if project_count > 0 {
        let key = "@root:project".to_owned();
        let is_folded = !searching && folded.contains(&key);
        out.push(DocTreeRow::Dir {
            key: key.clone(),
            name: "项目文档".into(),
            depth: 0,
            count: project_count,
            folded: is_folded,
            root_kind: Some(Kind::Project),
        });
        if !is_folded {
            project_root.flatten(&key, 1, pages, folded, searching, &mut out);
        }
    }
    let vault_count = vault_root.count();
    if vault_count > 0 {
        let key = "@root:vault".to_owned();
        let is_folded = !searching && folded.contains(&key);
        out.push(DocTreeRow::Dir {
            key: key.clone(),
            name: format!("文档库 · {vault_name}"),
            depth: 0,
            count: vault_count,
            folded: is_folded,
            root_kind: Some(Kind::Knowledge),
        });
        if !is_folded {
            vault_root.flatten(&key, 1, pages, folded, searching, &mut out);
        }
    }
    out
}

/// 只有已确认的新文档根能启动监听。监听不可用时保留定时校对和明确的提示。
pub(super) struct Opened {
    drafts: Box<Drafts>,
    vault: LocalVault,
    shelf: Arc<Shelf>,
    watcher: Option<Arc<DocumentWatch>>,
    warning: Option<String>,
}

/// 后台只返回磁盘事实。保存成功后刷新失败也要区分，避免用户重复建立文档。
pub(super) enum Response {
    Code(Box<code::Reply>),
    Draft(Box<drafts::Reply>),
    Archive(Box<editing::Archive>),
    Ask(VaultPlan, PathBuf),
    Open(Opened),
    Updated(io::Result<Arc<Shelf>>, Option<String>),
    Conflict(Conflict),
    Original(String, Arc<str>),
}

impl Response {
    /// 复用登记窗口的请求序号，在同一窗口串行发布结果。
    fn outcome(self) -> Outcome {
        Outcome::Documents(Box::new(self))
    }

    /// 先订阅再读取，覆盖首次枚举期间发生的外部修改。
    fn open(vault: LocalVault) -> io::Result<Outcome> {
        let (watcher, warning) = match vault.watch() {
            Ok(watch) => (Some(Arc::new(watch)), None),
            Err(e) => (None, Some(format!("监听不可用，定时校对 · {e}"))),
        };
        let shelf = Arc::new(vault.refresh(None, false)?);
        Ok(Self::Open(Opened {
            drafts: Box::new(vault.editor_drafts()?),
            vault,
            shelf,
            watcher,
            warning,
        })
        .outcome())
    }
}

/// 编辑时锁住打开版。表单和 YAML 共享一份原文，草稿不覆盖磁盘。
struct Editor {
    before: Option<Arc<Page>>,
    kind: Kind,
    id: Entity<InputState>,
    title: Entity<InputState>,
    slug: Entity<InputState>,
    body: Entity<TextareaState>,
    raw: Entity<EditorState>,
    yaml: bool,
    conflict: Option<Conflict>,
}

/// 每个文档视图独占搜索、目录树折叠状态、后台任务与停靠选择。
pub(super) struct Desk {
    code: Option<code::Pane>,
    opened: Opened,
    search: Entity<InputState>,
    visible: Vec<String>,
    tree_mode: bool,
    folded: BTreeSet<String>,
    tree_rows: Vec<DocTreeRow>,
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    panes: Entity<ResizableState>,
    _sizing: Subscription,
    fallback: bool,
    frozen: Option<String>,
    editor: Option<Editor>,
    _events: Subscription,
    _timer: Task<()>,
    query: Option<Task<()>>,
}

impl Desk {
    /// 只返回本区本次快照内的唯一文档。
    fn page(&self) -> Option<&Arc<Page>> {
        self.opened.shelf.library.pages.get(self.selected.as_ref()?)
    }

    /// 返回当前文档库目录显示名。
    fn vault_name(&self) -> String {
        self.opened
            .vault
            .root()
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("vault")
            .to_owned()
    }

    /// 根据可见文档、树/平铺模式与搜索状态重建扁平目录树行。
    fn rebuild_tree(&mut self, cx: &App) {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.rebuild_tree_with_searching(searching);
    }

    fn rebuild_tree_with_searching(&mut self, searching: bool) {
        let vault_name = self.vault_name();
        self.tree_rows = build_doc_tree(
            &self.visible,
            &self.opened.shelf.library.pages,
            &vault_name,
            self.tree_mode,
            &self.folded,
            searching,
        );
    }

    /// 查找文档 ID 在当前扁平 `tree_rows` 中的行索引。
    fn doc_row_index(&self, id: &str) -> Option<usize> {
        self.tree_rows
            .iter()
            .position(|row| matches!(row, DocTreeRow::Doc { id: row_id, .. } if row_id == id))
    }

    /// 展开目标文档所属根组及全部祖先目录（兼容 Compact Folders 合并键）。
    fn unfold_ancestors(&mut self, id: &str, cx: &App) {
        let Some(page) = self.opened.shelf.library.pages.get(id) else {
            return;
        };
        let (root_key, rel) = if page.document.kind == Kind::Project {
            (
                "@root:project",
                strip_project_prefix(&page.path).unwrap_or(&page.path),
            )
        } else {
            ("@root:vault", page.path.as_path())
        };
        let parent_rel = rel
            .parent()
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        let prefix = format!("{root_key}/");
        self.folded.retain(|key| {
            if key == root_key {
                return false;
            }
            if let Some(sub) = key.strip_prefix(&prefix)
                && !parent_rel.is_empty()
                && (parent_rel == sub || parent_rel.starts_with(&format!("{sub}/")))
            {
                return false;
            }
            true
        });
        self.rebuild_tree(cx);
    }

    /// 切换单个目录节点折叠状态。
    fn toggle_folder(&mut self, key: String, cx: &App) {
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        self.rebuild_tree(cx);
    }

    /// 切换全部子目录折叠或全部展开。
    fn toggle_collapse_all(&mut self, cx: &App) {
        if self.folded.is_empty() {
            let sub_dirs: BTreeSet<String> = self
                .tree_rows
                .iter()
                .filter_map(|row| match row {
                    DocTreeRow::Dir { key, depth, .. } if *depth >= 1 => Some(key.clone()),
                    _ => None,
                })
                .collect();
            if sub_dirs.is_empty() {
                self.folded = self
                    .tree_rows
                    .iter()
                    .filter_map(|row| match row {
                        DocTreeRow::Dir { key, .. } => Some(key.clone()),
                        _ => None,
                    })
                    .collect();
            } else {
                self.folded = sub_dirs;
            }
        } else {
            self.folded.clear();
        }
        self.rebuild_tree(cx);
    }

    /// 由共享查找命令聚焦，编辑期间保留编辑器焦点。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if let Some(p) = &self.code {
            p.focus(window, cx)
        } else if self.editor.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// 失联与索引降级不会显示成成功。
    pub(super) fn status(&self) -> String {
        if let Some(code) = &self.code {
            return code.status();
        }
        if let Some(e) = &self.frozen {
            return format!("已冻结上次快照 · {e} · ⌘R 重新核对");
        }
        if let Some(editor) = &self.editor {
            return if editor.conflict.is_some() {
                "磁盘内容已改变 · 可核对三版并载入合并建议，原文尚未替换".into()
            } else {
                "本地草稿 · 正文需有一个一级标题 · 保存时重新核对磁盘版".into()
            };
        }
        let shelf = &self.opened.shelf;
        let mode = shelf
            .warning
            .as_deref()
            .or(self.opened.warning.as_deref())
            .unwrap_or(if self.fallback {
                "原文查询 · 可重建索引"
            } else {
                "本区文档"
            });
        format!(
            "{} / {} 篇   ·   {mode}   ·   {}",
            self.visible.len(),
            shelf.library.pages.len(),
            self.opened.vault.root().display()
        )
    }

    /// 搜索只改变可见集合，外部更新后优先保留同一 ID 的选择。
    fn display(&mut self, rows: Vec<String>, fallback: bool, cx: &App) {
        self.visible = rows;
        self.fallback = fallback;
        self.rebuild_tree(cx);
        if !self
            .selected
            .as_ref()
            .is_some_and(|id| self.visible.contains(id))
        {
            self.selected = self.tree_rows.iter().find_map(|row| match row {
                DocTreeRow::Doc { id, .. } => Some(id.clone()),
                _ => None,
            }).or_else(|| self.visible.first().cloned());
            if let Some(id) = self.selected.clone() {
                self.unfold_ancestors(&id, cx);
                if let Some(pos) = self.doc_row_index(&id) {
                    self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                }
            } else {
                self.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
            }
        }
    }

    /// 搜索与监听可交错，旧查询由任务句柄取消，结果再核对快照和输入。
    fn filter(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.query = None;
        let query = self.search.read(cx).value();
        let shelf = self.opened.shelf.clone();
        if query.trim().is_empty() {
            self.display(shelf.library.pages.keys().cloned().collect(), false, cx);
            cx.notify();
            return;
        }
        // 新快照已经排除删除或重号项，检索返回前也不能保留失效的列表行。
        self.visible
            .retain(|id| shelf.library.pages.contains_key(id));
        self.rebuild_tree(cx);
        let vault = self.opened.vault.clone();
        self.query = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let needle = query.trim().to_owned();
            let snapshot = shelf.clone();
            let found = cx
                .background_spawn(async move { vault.search(&snapshot, &needle) })
                .await;
            let _ = owner.update(cx, |view, cx| {
                let Some(desk) = &mut view.desk else { return };
                if !Arc::ptr_eq(&desk.opened.shelf, &shelf) || desk.search.read(cx).value() != query
                {
                    return;
                }
                match found {
                    Ok((rows, fallback)) => desk.display(rows, fallback, cx),
                    Err(e) => desk.frozen = Some(e.to_string()),
                }
                cx.notify();
            });
        }));
    }
}

impl WorkspacePreview {
    /// 拦截切区、刷新、关闭等可能丢失草稿的入口。
    pub(super) fn editing(&self) -> bool {
        self.desk
            .as_ref()
            .is_some_and(|d| d.editor.is_some() || d.code.is_some())
            || self.editing_work()
    }

    /// 登记、策略预览和保存各自独占窗口。
    pub(super) fn may_switch_view(&self) -> bool {
        self.session.profile.is_some()
            && self.selection.is_none()
            && self.policy.is_none()
            && !self.busy()
            && !self.editing()
    }

    /// 从其他视图跳转至「文档」页并定位到指定文档 ID。
    pub(super) fn open_document_by_id(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(desk) = &mut self.desk
            && desk.opened.shelf.library.pages.contains_key(&id)
        {
            desk.selected = Some(id.clone());
            desk.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            desk.display(
                desk.opened.shelf.library.pages.keys().cloned().collect(),
                false,
                cx,
            );
            desk.unfold_ancestors(&id, cx);
            if let Some(pos) = desk.doc_row_index(&id) {
                desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            self.set_active_view(PrimaryView::Documents, cx);
            self.focus_if_active(window, cx);
            cx.notify();
            return;
        }
        self.pending_doc_id = Some(id);
        self.open_documents(window, cx);
    }

    /// 进入时只读检查本区绑定。首次使用必须经过专门的确认按钮。
    pub(super) fn open_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_switch_view() || window.has_active_dialog(cx) {
            return;
        }
        if let Some(profile) = &self.session.profile {
            let entry = profile.workspace.clone();
            self.run_read(
                Lane::Documents,
                "核对文档根",
                Some(entry.key.0.to_string()),
                window,
                cx,
                move |db, _| match db.inspect_vault(&entry)? {
                    VaultStatus::Proposed(plan) => {
                        Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                    }
                    VaultStatus::Ready(vault) => Response::open(vault),
                },
            );
        }
    }

    /// 只向用户展示已核对的新路径、布局与配置入口，回车不能确认写入。
    pub(super) fn ask_vault(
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
                .width(px(520.))
                .title("初始化文档库")
                .description(format!("{source}，将创建空文档库与本地索引。"))
                .child(shell::field(0, "文档库位置", root.clone(), cx))
                .child(shell::field(1, "目录结构", names.clone(), cx))
                .child(shell::field(
                    2,
                    "属性映射",
                    if mapping.is_empty() {
                        "内置默认".into()
                    } else {
                        mapping.clone()
                    },
                    cx,
                ))
                .child(
                    div()
                        .px_3()
                        .pt_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("如需自定义路径或目录名，请先前往「设置 → 文档库」。"),
                )
                .footer(DialogFooter::new().child(cancel).child(confirm))
        });
    }

    /// 合并短时事件。长时间无消息也核对一次，兼顾唤醒和无系统监听的环境。
    fn monitor(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |owner, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                let result = cx.update(|window, cx| {
                    owner.update(cx, |view, cx| {
                        if !view.is_active_view(PrimaryView::Documents) {
                            return;
                        }
                        let Some(desk) = &view.desk else { return };
                        if view.busy() || view.editing() || window.has_active_dialog(cx) {
                            return;
                        }
                        let full = last.elapsed() >= Duration::from_secs(60);
                        let pending = desk.opened.watcher.as_ref().is_some_and(|w| w.pending());
                        if full || (pending && desk.frozen.is_none()) {
                            if full {
                                last = Instant::now();
                            }
                            view.refresh_documents(full, false, window, cx);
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
    pub(super) fn show_documents(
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
                    visible: vec![],
                    tree_mode: true,
                    folded: BTreeSet::new(),
                    tree_rows: vec![],
                    selected: None,
                    scroll: UniformListScrollHandle::new(),
                    panes,
                    _sizing: sizing,
                    fallback: false,
                    frozen: None,
                    editor: None,
                    _events: events,
                    _timer: Self::monitor(window, cx),
                    query: None,
                };
                desk.filter(cx);
                if let Some(target_id) = self.pending_doc_id.take()
                    && desk.opened.shelf.library.pages.contains_key(&target_id)
                {
                    desk.selected = Some(target_id.clone());
                    desk.unfold_ancestors(&target_id, cx);
                    if let Some(pos) = desk.doc_row_index(&target_id) {
                        desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                    }
                }
                self.desk = Some(desk);
                self.set_active_view(PrimaryView::Documents, cx);
                self.focus_if_active(window, cx);
            }
            Response::Updated(result, saved) => {
                let Some(desk) = &mut self.desk else { return };
                if let Some(id) = saved {
                    desk.editor = None;
                    desk.selected = Some(id);
                    desk.search
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    window.focus(&self.focus, cx);
                }
                match result {
                    Ok(shelf) => {
                        desk.opened.shelf = shelf;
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
                    }
                    Err(error) => desk.frozen = Some(error.to_string()),
                }
            }
            Response::Conflict(conflict) => {
                if let Some(editor) = self.desk.as_mut().and_then(|d| d.editor.as_mut()) {
                    editor.conflict = Some(conflict);
                    self.show_conflict(window, cx);
                }
            }
            Response::Original(name, raw) => Self::show_raw(name, raw, window, cx),
        }
    }

    /// 使用同一读取入口处理手动刷新、外部事件、定期复核和强制重建。
    pub(super) fn refresh_documents(
        &mut self,
        full: bool,
        rebuild: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &self.desk else { return };
        if self.editing() {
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
        self.run_read(Lane::Documents, message, dedup, window, cx, move |_, cancel| {
            let result = match watch {
                Some(watch) if !rebuild => watch.refresh_cancellable(&shelf, full, &cancel),
                _ => vault.refresh_cancellable(Some(&shelf), rebuild, &cancel),
            };
            Ok(Response::Updated(result.map(Arc::new), None).outcome())
        });
    }

    /// 新文档用户可填业务 ID，已有文档锁定 ID、工作区和状态。
    fn start_editor(&mut self, new: Option<Kind>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy()
            || self
                .desk
                .as_ref()
                .is_some_and(|d| d.editor.is_some() || d.code.is_some() && new.is_some())
        {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        if desk.frozen.is_some() {
            return;
        }
        let before = desk.page().filter(|_| new.is_none()).cloned();
        if before
            .as_ref()
            .is_some_and(|p| p.document.kind == Kind::Project)
        {
            return;
        }
        let Some(kind) = new.or_else(|| before.as_ref().map(|p| p.document.kind)) else {
            return;
        };
        let id = before
            .as_ref()
            .map(|p| p.document.key.id.clone())
            .unwrap_or_else(Draft::suggested_id);
        let title = before
            .as_ref()
            .map(|p| p.document.title.clone())
            .unwrap_or_default();
        let body = before
            .as_ref()
            .map(|p| p.body().replace("\r\n", "\n"))
            .unwrap_or_default();
        let editor = Editor {
            raw: cx.new(|cx| {
                EditorState::new(window, cx)
                    .line_number(true)
                    .searchable(true)
                    .default_value(
                        before
                            .as_ref()
                            .map(|p| p.raw.to_string())
                            .unwrap_or_default(),
                    )
            }),
            yaml: false,
            before,
            kind,
            id: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("唯一文档 ID")
                    .default_value(id)
            }),
            title: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("文档标题")
                    .default_value(title)
            }),
            slug: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("可选简短需求概述（如：工作树中文简述；留空按标题推导）")
            }),
            body: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(12)
                    .placeholder("Markdown 正文 · 用 # 加空格写一级标题，可插入同区双链")
                    .default_value(body)
            }),
            conflict: None,
        };
        editor.title.read(cx).focus_handle(cx).focus(window, cx);
        desk.editor = Some(editor);
        self.error = None;
        cx.notify();
    }

    /// 仅由保存按钮发起持久化。用户核对的打开版传至锁内，冲突不替换编辑器。
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desk) = &self.desk else { return };
        let Some(editor) = &desk.editor else { return };
        let before = editor.before.clone();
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
        let slug_raw = editor.slug.read(cx).value().trim().to_owned();
        let mut draft = Draft {
            id: editor.id.read(cx).value().trim().into(),
            title: editor.title.read(cx).value().to_string(),
            slug: (!slug_raw.is_empty()).then_some(slug_raw.clone()),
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
                None => {
                    if draft.kind == Kind::Requirement
                        && let Some(db) = db.as_ref()
                        && let Ok(inputs) = PolicyStore::inputs(db, ws_key, Source::Active)
                    {
                        let effective = inputs
                            .active
                            .resolve(".", &Evidence::default(), None, &[])
                            .map_err(io::Error::other)?;
                        let (style, max_chars) = slug_policy(&effective)
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                        let explicit = (!slug_raw.is_empty()).then_some(slug_raw.as_str());
                        if style != SlugStyle::DocSlug || explicit.is_some() {
                            match resolve_slug(
                                explicit,
                                None,
                                Some(&draft.title),
                                style,
                                max_chars,
                            ) {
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

    /// 明确放弃后读取最新磁盘版本，不再基于冲突前的旧记录继续编辑。
    fn discard_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if let Some(desk) = &mut self.desk {
            desk.editor = None;
            window.focus(&self.focus, cx);
            self.refresh_documents(true, false, window, cx);
        }
    }

    /// 只从当前核验失败的路径中读取，原文没有任何保存入口。
    fn inspect_issue(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::WorkspaceKey;

    fn mock_page(ws: WorkspaceKey, path: &str, raw: &str) -> Result<Arc<Page>, String> {
        let layout = gitspace_domain::documents::Layout::default();
        Page::parse(ws, &layout, PathBuf::from(path), raw.into()).map(Arc::new)
    }

    /// 验证目录树分组、紧凑空目录合并、单文件原生需求目录提升与搜索自动展开。
    #[::core::prelude::v1::test]
    fn builds_compact_doc_tree_with_hoisting_and_search_unfold() -> Result<(), String> {
        let ws = WorkspaceKey::fresh();
        let arch = mock_page(ws, "@project/docs/02-架构与交互设计.md", "# 架构\n")?;
        let req = mock_page(
            ws,
            "需求/2026/REQ-1__示例/需求.md",
            &format!(
                "---\nschema_version: 1\nid: REQ-1\nworkspace: \"{}\"\ntitle: 示例\nslug: 示例\nstate: new\nround: 1\nacceptance: pending\n---\n# 示例\n",
                ws.0
            ),
        )?;
        let note = mock_page(ws, "项目总览.md", "# 总览\n")?;
        let mut pages = BTreeMap::new();
        for p in [arch.clone(), req.clone(), note.clone()] {
            pages.insert(p.document.key.id.clone(), p);
        }
        let visible: Vec<String> = pages.keys().cloned().collect();
        let rows = build_doc_tree(&visible, &pages, "knowledge", true, &BTreeSet::new(), false);

        assert!(matches!(
            rows.first(),
            Some(DocTreeRow::Dir { name, root_kind: Some(Kind::Project), count: 1, .. })
                if name == "项目文档"
        ));
        assert!(rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Dir { name, .. } if name == "需求/2026"
        )));
        // 原生单文件需求目录 `REQ-1__示例` 应被提升，不再出现多余子目录。
        assert!(!rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Dir { name, .. } if name.contains("REQ-1__")
        )));
        assert!(rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, depth: 2 } if id == "REQ-1"
        )));

        // 折叠项目根后文档隐藏；搜索态下自动忽略折叠并显示命中项。
        let folded = BTreeSet::from(["@root:project".to_owned()]);
        let collapsed = build_doc_tree(&visible, &pages, "knowledge", true, &folded, false);
        assert!(!collapsed.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, .. } if id == &arch.document.key.id
        )));
        let searched = build_doc_tree(&visible, &pages, "knowledge", true, &folded, true);
        assert!(searched.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, .. } if id == &arch.document.key.id
        )));
        Ok(())
    }
}
