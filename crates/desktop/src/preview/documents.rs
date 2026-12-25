//! 本区文档会话。监听、检索和编辑器与视图同寿命，所有磁盘操作都在后台。

mod code;
mod drafts;
mod graph;
mod inspector;
mod markdown;
mod markup;
mod switcher;
pub(in crate::preview) mod view;
use inspector::DocRightTab;
pub(in crate::preview) use markdown::{
    CalloutToggleHandler, CompiledMarkdown, ImageResolver, LinkHandler, LinkPreviewInfo,
    LinkPreviewResolver, LinkResolvedChecker, MarkdownLink, MarkdownRenderHooks,
    render_compiled_blocks, render_compiled_markdown_interactive,
};

use super::*;
use crate::preview::git::syntax::{Lang, highlight_line};
use gitspace_application::{
    documents::{
        Conflict, DocumentStore, Page, SaveError, SearchHit, SearchQuery, create_document,
        create_file_document, save_raw,
    },
    editor::{self as editing, Drafts},
    policy::{PolicyStore, Source},
};
use gitspace_domain::{
    discovery::Evidence,
    documents::{
        Changes, Draft, Kind, Layout, parse_extra_path, parse_numeric_prefix, strip_project_prefix,
        valid_extension,
    },
    trees::{SlugStyle, resolve_slug, slug_policy},
};
use gitspace_workspace::{
    DocumentWatch, FileStamp, LocalVault, RequirementArtifacts, Shelf, VaultPlan, VaultStatus,
    inspect_requirement_dir_artifacts,
};
use gpui_kit::component::{
    input::{Editor as CodeEditor, EditorState, InputEvent, InputState},
    resizable::{ResizableState, h_resizable, resizable_panel},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

/// 文档阅读/编辑三态视图模式（决策 1A）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DocViewMode {
    /// 纯阅读模式：克制高信噪比排版渲染。
    #[default]
    Reading,
    /// 左右分屏模式：左侧 Markdown 源码、右侧 150ms 防抖同步预览。
    Split,
    /// 纯源码模式：全宽原文编辑（只读文档下为只读源码浏览）。
    Source,
}

impl DocViewMode {
    /// 解析持久化字符串（未知取值安全回退阅读态）。
    pub(super) fn from_str(raw: &str) -> Self {
        match raw {
            "split" => Self::Split,
            "source" => Self::Source,
            _ => Self::Reading,
        }
    }

    /// 序列化为持久化字符串。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Reading => "reading",
            Self::Split => "split",
            Self::Source => "source",
        }
    }
}

/// `[[` 双链补全候选条目（支持文档匹配与 `#标题` 二级补全）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WikiSuggestItem {
    /// 插入到 `[[` 后的文本（如 `REQ-20261222-001` 或 `DOC-1#二级标题`）。
    pub insert_text: String,
    /// 主标题显示。
    pub label: String,
    /// 右侧副标题（ID / 路径 / 锚点提示）。
    pub detail: String,
}

/// 编辑器内当前激活的 `[[` 自动补全状态。
#[derive(Clone, Debug)]
pub(super) struct WikiSuggest {
    /// `[[` 后第一个字符在编辑器文本中的 UTF-8 字节偏移。
    pub replace_start: usize,
    /// 光标当前的 UTF-8 字节偏移。
    pub replace_end: usize,
    /// 候选列表（最多 12 项）。
    pub items: Vec<WikiSuggestItem>,
    /// 当前键盘高亮索引。
    pub selected: usize,
}

/// 单行语法高亮文本 `(原文, 高亮区间列表)`。
pub(super) type HighlightedLine = (String, Vec<(Range<usize>, HighlightStyle)>);

/// 缓存的脚本语法高亮行清单。
pub(super) type CachedScriptLines = Arc<Vec<HighlightedLine>>;

/// 侧栏文档类型过滤胶囊。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DocFilter {
    #[default]
    All,
    Requirements,
    Knowledge,
    Scripts,
    Project,
}

impl DocFilter {
    /// 显示标签。
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Requirements => "需求",
            Self::Knowledge => "知识",
            Self::Scripts => "脚本",
            Self::Project => "项目",
        }
    }

    /// 判断文档是否符合当前过滤器。
    pub(super) fn matches(self, page: &Page) -> bool {
        match self {
            Self::All => true,
            Self::Requirements => {
                page.document.kind == Kind::Requirement || page.document.owner_requirement.is_some()
            }
            Self::Knowledge => {
                page.document.kind == Kind::Knowledge && page.document.format.is_markdown()
            }
            Self::Scripts => !page.document.format.is_markdown(),
            Self::Project => page.document.kind == Kind::Project,
        }
    }
}

/// 侧栏目录树分组方式（决策 2A：默认语义四组，可切物理目录树或平铺）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DocTreeGrouping {
    /// 语义四组：知识库 / 需求文档 / 挂载目录 / 项目与架构（只读）。
    #[default]
    Semantic,
    /// 物理目录树：文档库根 / 额外目录 / 项目文档。
    Physical,
    /// 平铺列表。
    Flat,
}

impl DocTreeGrouping {
    /// 持久化字符串键。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Semantic => "semantic",
            Self::Physical => "physical",
            Self::Flat => "flat",
        }
    }

    /// 从持久化配置恢复分组方式。
    pub(super) fn from_str(raw: &str) -> Self {
        match raw {
            "physical" => Self::Physical,
            "flat" => Self::Flat,
            _ => Self::Semantic,
        }
    }

    /// 循环切换分组模式。
    pub(super) fn next(self) -> Self {
        match self {
            Self::Semantic => Self::Physical,
            Self::Physical => Self::Flat,
            Self::Flat => Self::Semantic,
        }
    }
}

/// 编辑器模式：原生 Markdown 文档或脚本/配置文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditorMode {
    Markdown,
    Script,
}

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
        extra_id: Option<String>,
        req_id: Option<String>,
        hidden: bool,
        rel_dir: Option<String>,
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

    fn is_hoistable_req(
        &self,
        name: &str,
        pages: &BTreeMap<String, Arc<Page>>,
        always_show_folder: bool,
    ) -> bool {
        if always_show_folder {
            return false;
        }
        self.dirs.is_empty()
            && self.files.len() == 1
            && name.contains("__")
            && pages
                .get(&self.files[0].1)
                .is_some_and(|p| p.document.kind == Kind::Requirement)
    }

    fn detect_req_id(&self, pages: &BTreeMap<String, Arc<Page>>) -> Option<String> {
        self.files.iter().find_map(|(_, id)| {
            pages
                .get(id)
                .filter(|p| p.document.kind == Kind::Requirement)
                .map(|p| p.document.key.id.clone())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn flatten(
        &self,
        prefix: &str,
        rel_prefix: &str,
        depth: usize,
        pages: &BTreeMap<String, Arc<Page>>,
        folded: &BTreeSet<String>,
        searching: bool,
        layout: &Layout,
        show_hidden: bool,
        can_hide: bool,
        out: &mut Vec<DocTreeRow>,
    ) {
        let always_show_folder = layout.session_docs.always_show_folder;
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
            if child.is_hoistable_req(name, pages, always_show_folder) {
                hoisted.extend(child.files.iter().cloned());
                continue;
            }
            // 单链空目录自动合并（Compact Folders），但避免吞并需求目录。
            let mut compact_name = name.clone();
            let mut node = child;
            while node.files.is_empty() && node.dirs.len() == 1 {
                let Some((sub_name, sub_node)) = node.dirs.iter().next() else {
                    break;
                };
                if sub_node.is_hoistable_req(sub_name, pages, always_show_folder)
                    || sub_node.detect_req_id(pages).is_some()
                {
                    break;
                }
                compact_name.push('/');
                compact_name.push_str(sub_name);
                node = sub_node;
            }
            let child_rel = if rel_prefix.is_empty() {
                compact_name.clone()
            } else {
                format!("{rel_prefix}/{compact_name}")
            };
            let is_hidden = can_hide && layout.is_hidden_path(&child_rel);
            if is_hidden && !searching && !show_hidden {
                continue;
            }
            let key = format!("{prefix}/{compact_name}");
            let is_folded = !searching && folded.contains(&key);
            let req_id = node.detect_req_id(pages);
            out.push(DocTreeRow::Dir {
                key: key.clone(),
                name: compact_name,
                depth,
                count: node.count(),
                folded: is_folded,
                root_kind: None,
                extra_id: None,
                req_id,
                hidden: is_hidden,
                rel_dir: can_hide.then_some(child_rel.clone()),
            });
            if !is_folded {
                node.flatten(
                    &key,
                    &child_rel,
                    depth + 1,
                    pages,
                    folded,
                    searching,
                    layout,
                    show_hidden,
                    can_hide,
                    out,
                );
            }
        }
        let file_rank = |p: &Path, id: &str| {
            let is_req = pages
                .get(id)
                .is_some_and(|pg| pg.document.kind == Kind::Requirement);
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let seq = parse_numeric_prefix(name);
            let bucket = if is_req {
                0u8
            } else if seq.is_some() {
                1u8
            } else {
                2u8
            };
            (bucket, seq.unwrap_or(u32::MAX))
        };
        let mut files: Vec<&(PathBuf, String)> = self.files.iter().chain(hoisted.iter()).collect();
        files.sort_by(|a, b| {
            file_rank(&a.0, &a.1)
                .cmp(&file_rank(&b.0, &b.1))
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        for (_, id) in files {
            out.push(DocTreeRow::Doc {
                id: id.clone(),
                depth,
            });
        }
    }
}

/// 将可见文档集合按目录树或平铺模式投影为 `uniform_list` 所需的扁平行列表。
#[allow(clippy::too_many_arguments)]
pub(super) fn build_doc_tree(
    visible: &[String],
    pages: &BTreeMap<String, Arc<Page>>,
    vault_name: &str,
    grouping: DocTreeGrouping,
    folded: &BTreeSet<String>,
    searching: bool,
    layout: &Layout,
    show_hidden: bool,
) -> Vec<DocTreeRow> {
    if grouping == DocTreeGrouping::Flat {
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
    if grouping == DocTreeGrouping::Semantic {
        let mut know_node = DocNode::default();
        let mut req_node = DocNode::default();
        let mut extra_roots: BTreeMap<String, DocNode> = BTreeMap::new();
        let mut proj_node = DocNode::default();
        for id in visible {
            let Some(page) = pages.get(id) else {
                continue;
            };
            let (target, rel) = match &page.document.origin {
                gitspace_domain::documents::DocOrigin::ExtraDir { id: extra_id, .. } => {
                    if !searching
                        && !show_hidden
                        && layout.extra_dir(extra_id).is_some_and(|d| !d.visible)
                    {
                        continue;
                    }
                    let rest = parse_extra_path(&page.path)
                        .map(|(_, r)| r)
                        .unwrap_or(&page.path);
                    (extra_roots.entry(extra_id.clone()).or_default(), rest)
                }
                gitspace_domain::documents::DocOrigin::ProjectReadOnly { .. } => (
                    &mut proj_node,
                    strip_project_prefix(&page.path).unwrap_or(&page.path),
                ),
                gitspace_domain::documents::DocOrigin::VaultRequirement
                | gitspace_domain::documents::DocOrigin::VaultSessionArtifact { .. } => {
                    if !searching
                        && !show_hidden
                        && layout.is_hidden_path(&page.path.to_string_lossy())
                    {
                        continue;
                    }
                    (&mut req_node, page.path.as_path())
                }
                gitspace_domain::documents::DocOrigin::VaultKnowledge => {
                    if !searching
                        && !show_hidden
                        && layout.is_hidden_path(&page.path.to_string_lossy())
                    {
                        continue;
                    }
                    (&mut know_node, page.path.as_path())
                }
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
        let know_count = know_node.count();
        if know_count > 0 {
            let key = "@group:knowledge".to_owned();
            let is_folded = !searching && folded.contains(&key);
            out.push(DocTreeRow::Dir {
                key: key.clone(),
                name: "知识库".into(),
                depth: 0,
                count: know_count,
                folded: is_folded,
                root_kind: Some(Kind::Knowledge),
                extra_id: None,
                req_id: None,
                hidden: false,
                rel_dir: None,
            });
            if !is_folded {
                know_node.flatten(
                    &key,
                    "",
                    1,
                    pages,
                    folded,
                    searching,
                    layout,
                    show_hidden,
                    true,
                    &mut out,
                );
            }
        }
        let req_count = req_node.count();
        if req_count > 0 {
            let key = "@group:requirements".to_owned();
            let is_folded = !searching && folded.contains(&key);
            out.push(DocTreeRow::Dir {
                key: key.clone(),
                name: "需求文档".into(),
                depth: 0,
                count: req_count,
                folded: is_folded,
                root_kind: Some(Kind::Requirement),
                extra_id: None,
                req_id: None,
                hidden: false,
                rel_dir: None,
            });
            if !is_folded {
                req_node.flatten(
                    &key,
                    "",
                    1,
                    pages,
                    folded,
                    searching,
                    layout,
                    show_hidden,
                    true,
                    &mut out,
                );
            }
        }
        let extra_total: usize = extra_roots.values().map(DocNode::count).sum();
        if extra_total > 0 {
            let gkey = "@group:extra".to_owned();
            let gfolded = !searching && folded.contains(&gkey);
            out.push(DocTreeRow::Dir {
                key: gkey.clone(),
                name: "挂载目录".into(),
                depth: 0,
                count: extra_total,
                folded: gfolded,
                root_kind: None,
                extra_id: None,
                req_id: None,
                hidden: false,
                rel_dir: None,
            });
            if !gfolded {
                for (extra_id, node) in extra_roots {
                    let count = node.count();
                    if count == 0 {
                        continue;
                    }
                    let cfg = layout.extra_dir(&extra_id);
                    let mode_tag = if cfg.is_some_and(|d| d.writable) {
                        "可写"
                    } else {
                        "只读"
                    };
                    let label = format!(
                        "{} · {mode_tag}",
                        cfg.map(|d| d.label.as_str()).unwrap_or(&extra_id)
                    );
                    let hidden = cfg.is_some_and(|d| !d.visible);
                    let root_kind = if cfg.is_some_and(|d| d.writable) {
                        Kind::Knowledge
                    } else {
                        Kind::Project
                    };
                    let key = format!("@root:extra:{extra_id}");
                    let is_folded = !searching && folded.contains(&key);
                    out.push(DocTreeRow::Dir {
                        key: key.clone(),
                        name: label,
                        depth: 1,
                        count,
                        folded: is_folded,
                        root_kind: Some(root_kind),
                        extra_id: Some(extra_id.clone()),
                        req_id: None,
                        hidden,
                        rel_dir: None,
                    });
                    if !is_folded {
                        node.flatten(
                            &key,
                            &format!("@extra/{extra_id}"),
                            2,
                            pages,
                            folded,
                            searching,
                            layout,
                            show_hidden,
                            true,
                            &mut out,
                        );
                    }
                }
            }
        }
        let proj_count = proj_node.count();
        if proj_count > 0 {
            let key = "@group:project".to_owned();
            let is_folded = !searching && folded.contains(&key);
            out.push(DocTreeRow::Dir {
                key: key.clone(),
                name: "项目与架构".into(),
                depth: 0,
                count: proj_count,
                folded: is_folded,
                root_kind: Some(Kind::Project),
                extra_id: None,
                req_id: None,
                hidden: false,
                rel_dir: None,
            });
            if !is_folded {
                proj_node.flatten(
                    &key,
                    "",
                    1,
                    pages,
                    folded,
                    searching,
                    layout,
                    show_hidden,
                    false,
                    &mut out,
                );
            }
        }
        return out;
    }
    let mut vault_root = DocNode::default();
    let mut extra_roots: BTreeMap<String, DocNode> = BTreeMap::new();
    let mut project_root = DocNode::default();
    for id in visible {
        let Some(page) = pages.get(id) else {
            continue;
        };
        let (target, rel) = if let Some((extra_id, rest)) = parse_extra_path(&page.path) {
            if !searching && !show_hidden && layout.extra_dir(extra_id).is_some_and(|d| !d.visible)
            {
                continue;
            }
            (extra_roots.entry(extra_id.to_owned()).or_default(), rest)
        } else if page.document.kind == Kind::Project {
            (
                &mut project_root,
                strip_project_prefix(&page.path).unwrap_or(&page.path),
            )
        } else {
            if !searching && !show_hidden && layout.is_hidden_path(&page.path.to_string_lossy()) {
                continue;
            }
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
            extra_id: None,
            req_id: None,
            hidden: false,
            rel_dir: None,
        });
        if !is_folded {
            vault_root.flatten(
                &key,
                "",
                1,
                pages,
                folded,
                searching,
                layout,
                show_hidden,
                true,
                &mut out,
            );
        }
    }
    for (extra_id, node) in extra_roots {
        let count = node.count();
        if count == 0 {
            continue;
        }
        let cfg = layout.extra_dir(&extra_id);
        let label = cfg.map(|d| d.label.as_str()).unwrap_or(&extra_id);
        let hidden = cfg.is_some_and(|d| !d.visible);
        let root_kind = if cfg.is_some_and(|d| d.writable) {
            Kind::Knowledge
        } else {
            Kind::Project
        };
        let key = format!("@root:extra:{extra_id}");
        let is_folded = !searching && folded.contains(&key);
        out.push(DocTreeRow::Dir {
            key: key.clone(),
            name: label.to_owned(),
            depth: 0,
            count,
            folded: is_folded,
            root_kind: Some(root_kind),
            extra_id: Some(extra_id.clone()),
            req_id: None,
            hidden,
            rel_dir: None,
        });
        if !is_folded {
            node.flatten(
                &key,
                &format!("@extra/{extra_id}"),
                1,
                pages,
                folded,
                searching,
                layout,
                show_hidden,
                true,
                &mut out,
            );
        }
    }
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
            extra_id: None,
            req_id: None,
            hidden: false,
            rel_dir: None,
        });
        if !is_folded {
            project_root.flatten(
                &key,
                "",
                1,
                pages,
                folded,
                searching,
                layout,
                show_hidden,
                false,
                &mut out,
            );
        }
    }
    out
}

/// 只有已确认的新文档根能启动监听。监听不可用时保留定时校对和明确的提示。
pub(super) struct Opened {
    drafts: Box<Drafts>,
    pub(super) vault: LocalVault,
    pub(super) shelf: Arc<Shelf>,
    pub(super) watcher: Option<Arc<DocumentWatch>>,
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
    pub(super) fn outcome(self) -> Outcome {
        Outcome::Documents(Box::new(self))
    }

    /// 先订阅再读取，覆盖首次枚举期间发生的外部修改；支持协作取消与复用已有快照。
    fn open(vault: LocalVault) -> io::Result<Outcome> {
        Self::open_cancellable(vault, None, &gitspace_workspace::CancelToken::new())
    }

    /// 可取消的文档库打开流程，支持跨视图复用同工作区 `Shelf` 缓存。
    fn open_cancellable(
        vault: LocalVault,
        previous: Option<&Shelf>,
        cancel: &gitspace_workspace::CancelToken,
    ) -> io::Result<Outcome> {
        let (watcher, warning) = match vault.watch() {
            Ok(watch) => (Some(Arc::new(watch)), None),
            Err(e) => (None, Some(format!("监听不可用，定时校对 · {e}"))),
        };
        let shelf = Arc::new(vault.refresh_cancellable(previous, false, cancel)?);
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

/// 编辑时锁住打开版与文件元数据指纹。表单/分屏/源码共享一份原文，草稿不覆盖磁盘。
struct Editor {
    draft_key: String,
    mode: EditorMode,
    view_mode: DocViewMode,
    before: Option<Arc<Page>>,
    opened_stamp: Option<FileStamp>,
    disk_changed: bool,
    dirty: bool,
    kind: Kind,
    target_dir: Option<PathBuf>,
    owner_req: Option<String>,
    filename: Entity<InputState>,
    extension: Entity<InputState>,
    id: Entity<InputState>,
    title: Entity<InputState>,
    slug: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<EditorState>,
    raw: Entity<EditorState>,
    yaml: bool,
    conflict: Option<Conflict>,
    wiki_suggest: Option<WikiSuggest>,
    split_preview_doc: Option<Arc<CompiledMarkdown>>,
    _preview_task: Option<Task<()>>,
    _body_watch: Subscription,
    _raw_watch: Subscription,
    _meta_watches: Vec<Subscription>,
}

/// 单工作区文档真 LRU + 字节预算缓存（超 512 KiB 原文不常驻，适配 16 GB 本机预算）。
pub(in crate::preview) struct DocLru<V> {
    entries: std::collections::VecDeque<((String, String, bool), V, usize)>,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl<V: Clone> DocLru<V> {
    pub(in crate::preview) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: std::collections::VecDeque::new(),
            max_entries: max_entries.max(1),
            max_bytes,
            total_bytes: 0,
        }
    }

    pub(in crate::preview) fn get(&mut self, key: &(String, String, bool)) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _, _)| k == key)?;
        let (k, v, b) = self.entries.remove(pos)?;
        let out = v.clone();
        self.entries.push_back((k, v, b));
        Some(out)
    }

    fn peek(&self, key: &(String, String, bool)) -> Option<&V> {
        self.entries
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, v, _)| v)
    }

    pub(in crate::preview) fn insert(
        &mut self,
        key: (String, String, bool),
        val: V,
        est_bytes: usize,
    ) {
        if est_bytes > self.max_bytes {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| k == &key)
            && let Some((_, _, old_b)) = self.entries.remove(pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old_b);
        }
        self.total_bytes = self.total_bytes.saturating_add(est_bytes);
        self.entries.push_back((key, val, est_bytes));
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            if let Some((_, _, old_b)) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(old_b);
            } else {
                self.total_bytes = 0;
                break;
            }
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&(String, String, bool)) -> bool) {
        let mut total = 0usize;
        self.entries.retain(|(k, _, b)| {
            if keep(k) {
                total = total.saturating_add(*b);
                true
            } else {
                false
            }
        });
        self.total_bytes = total;
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

type LocalGraphCache = std::cell::RefCell<
    Option<(
        (u64, String, usize),
        gitspace_application::documents::LocalGraph,
    )>,
>;
type BrokenLinkCache = std::cell::RefCell<(u64, bool, BTreeMap<String, Option<String>>)>;

/// 每个文档视图独占搜索、目录树折叠状态、预编译缓存、多文档草稿缓冲与后台任务。
pub(super) struct Desk {
    code: Option<code::Pane>,
    pub(super) opened: Opened,
    search: Entity<InputState>,
    doc_filter: DocFilter,
    tag_filters: BTreeSet<String>,
    tag_match_all: bool,
    available_tags: Vec<(String, usize)>,
    show_hidden: bool,
    visible: Vec<String>,
    search_hits: Vec<SearchHit>,
    grouping: DocTreeGrouping,
    right_tab: DocRightTab,
    sidebar_visible: bool,
    graph_hops: usize,
    health_scope_all: bool,
    folded: BTreeSet<String>,
    tree_rows: Vec<DocTreeRow>,
    selected: Option<String>,
    back_stack: Vec<String>,
    forward_stack: Vec<String>,
    scroll: UniformListScrollHandle,
    body_scroll: ScrollHandle,
    preview_scroll: ScrollHandle,
    script_scroll: UniformListScrollHandle,
    properties_expanded: bool,
    pub(super) session_strip_expanded: bool,
    toggled_callouts: BTreeSet<String>,
    highlight_slug: Option<String>,
    compiled_cache: DocLru<Arc<CompiledMarkdown>>,
    /// 单槽当前活跃文档缓存（即使原文 > 512 KiB 也复用，避免每帧重编译 AST）。
    active_compiled: Option<((String, String, bool), Arc<CompiledMarkdown>)>,
    script_lines_cache: DocLru<CachedScriptLines>,
    /// 单槽当前活跃脚本高亮缓存（即使原文 > 512 KiB 也复用，避免每帧重高亮）。
    active_script_lines: Option<((String, String, bool), CachedScriptLines)>,
    broken_link_candidates: BrokenLinkCache,
    local_graph_cache: LocalGraphCache,
    req_artifacts: BTreeMap<String, RequirementArtifacts>,
    req_artifacts_loading: BTreeSet<String>,
    draft_buffers: BTreeMap<String, Editor>,
    autosave_task: Option<Task<()>>,
    autosave_status: Option<String>,
    autosave_in_flight: bool,
    autosave_own_revision: bool,
    autosave_gen: u64,
    pending_draft_sync: bool,
    pub(super) last_dark: Option<bool>,
    selected_images: BTreeMap<String, PathBuf>,
    selected_disk_path: Option<PathBuf>,
    selected_meta_key: Option<(String, String)>,
    desk_generation: u64,
    last_synced_line: usize,
    panes: Entity<ResizableState>,
    pub(super) list_focus: FocusHandle,
    _sizing: Subscription,
    fallback: bool,
    pub(super) frozen: Option<String>,
    editor: Option<Editor>,
    _events: Subscription,
    _timer: Task<()>,
    query: Option<Task<()>>,
}

impl Desk {
    /// 判断当前文档是否存在激活草稿（不含后台已暂存的多文档草稿）。
    fn page(&self) -> Option<&Arc<Page>> {
        self.opened.shelf.library.pages.get(self.selected.as_ref()?)
    }

    /// 懒计算断链修复首条候选建议（仅在打开体检面板且文档代数变化时执行）。
    pub(super) fn broken_link_candidate(&self, target: &str) -> Option<String> {
        let mut cache = self.broken_link_candidates.borrow_mut();
        if !cache.1 || cache.0 != self.desk_generation {
            let mut next = BTreeMap::new();
            let lib = &self.opened.shelf.library;
            for brk in lib.health_report().broken_links.values().flatten() {
                if !brk.candidates.is_empty() || next.contains_key(&brk.target) {
                    continue;
                }
                let first =
                    gitspace_application::documents::suggest_link_candidates_for(lib, &brk.target)
                        .into_iter()
                        .next();
                next.insert(brk.target.clone(), first);
            }
            *cache = (self.desk_generation, true, next);
        }
        cache.2.get(target).and_then(|c| c.clone())
    }

    /// 懒计算并按 `(desk_generation, center_id, hops)` 缓存局部图谱。
    pub(super) fn local_graph_cached(
        &self,
        center_id: &str,
        hops: usize,
    ) -> gitspace_application::documents::LocalGraph {
        let mut cache = self.local_graph_cache.borrow_mut();
        if let Some(((desk_gen, id, h), graph)) = cache.as_ref()
            && *desk_gen == self.desk_generation
            && id == center_id
            && *h == hops
        {
            return graph.clone();
        }
        let built = self.opened.shelf.library.local_graph(center_id, hops);
        *cache = Some((
            (self.desk_generation, center_id.to_owned(), hops),
            built.clone(),
        ));
        built
    }

    /// 释放可重建的文档渲染与图谱缓存（后台标签闲置回收）。
    pub(super) fn trim_render_caches(&mut self) {
        self.compiled_cache.clear();
        self.active_compiled = None;
        self.script_lines_cache.clear();
        self.active_script_lines = None;
        *self.local_graph_cache.borrow_mut() = None;
        *self.broken_link_candidates.borrow_mut() = (0, false, BTreeMap::new());
    }

    /// 懒加载并缓存预编译 Markdown AST（真 LRU + 16 MiB 字节预算；> 512 KiB 写入单槽活跃缓存避免每帧重编）。
    pub(super) fn compiled_for_page(&mut self, page: &Page, dark: bool) -> Arc<CompiledMarkdown> {
        let key = (page.document.key.id.clone(), page.version.0.clone(), dark);
        if let Some(hit) = self.compiled_cache.get(&key) {
            return hit;
        }
        if let Some((active_key, active)) = &self.active_compiled
            && *active_key == key
        {
            return Arc::clone(active);
        }
        let line_offset = page
            .raw
            .get(..page.document.body_start)
            .map(|h| h.bytes().filter(|&b| b == b'\n').count())
            .unwrap_or(0);
        let compiled = Arc::new(CompiledMarkdown::compile(page.body(), line_offset, dark));
        if page.raw.len() <= 512 * 1024 {
            let est_bytes = page.body().len().saturating_mul(4).max(1024);
            self.compiled_cache
                .insert(key, Arc::clone(&compiled), est_bytes);
        } else {
            self.active_compiled = Some((key, Arc::clone(&compiled)));
        }
        compiled
    }

    /// 只读查询文档预编译缓存（先查 LRU 再查单槽活跃缓存，零克隆）。
    pub(super) fn peek_compiled(
        &self,
        key: &(String, String, bool),
    ) -> Option<Arc<CompiledMarkdown>> {
        if let Some(hit) = self.compiled_cache.peek(key) {
            return Some(Arc::clone(hit));
        }
        self.active_compiled
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| Arc::clone(v))
    }

    /// 懒加载并缓存脚本词法高亮行（真 LRU + 8 MiB 字节预算；> 512 KiB 写入单槽活跃缓存避免每帧重高亮）。
    pub(super) fn script_lines_for_page(&mut self, page: &Page, dark: bool) -> CachedScriptLines {
        let key = (page.document.key.id.clone(), page.version.0.clone(), dark);
        if let Some(hit) = self.script_lines_cache.get(&key) {
            return hit;
        }
        if let Some((active_key, active)) = &self.active_script_lines
            && *active_key == key
        {
            return Arc::clone(active);
        }
        let lang = Lang::from_path(&page.path);
        let lines: Vec<HighlightedLine> = page
            .raw
            .lines()
            .map(|line| {
                let hl = if lang != Lang::Plain {
                    highlight_line(lang, line, dark)
                } else {
                    Vec::new()
                };
                (line.to_owned(), hl)
            })
            .collect();
        let cached = Arc::new(lines);
        if page.raw.len() <= 512 * 1024 {
            let est_bytes = page.raw.len().saturating_mul(4).max(1024);
            self.script_lines_cache
                .insert(key, Arc::clone(&cached), est_bytes);
        } else {
            self.active_script_lines = Some((key, Arc::clone(&cached)));
        }
        cached
    }

    /// 只读查询脚本高亮缓存（先查 LRU 再查单槽活跃缓存，零克隆）。
    pub(super) fn peek_script_lines(
        &self,
        key: &(String, String, bool),
    ) -> Option<CachedScriptLines> {
        if let Some(hit) = self.script_lines_cache.peek(key) {
            return Some(Arc::clone(hit));
        }
        self.active_script_lines
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| Arc::clone(v))
    }

    /// 安排 150ms 防抖的分屏实时预览编译，同时后台解析本地图片路径（零渲染线程 I/O）。
    pub(super) fn schedule_split_preview(&mut self, cx: &mut Context<WorkspacePreview>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.mode != EditorMode::Markdown || editor.view_mode != DocViewMode::Split {
            return;
        }
        let text = editor.body.read(cx).value().to_string();
        let dark = cx.theme().is_dark();
        let draft_key = editor.draft_key.clone();
        let vault = self.opened.vault.clone();
        let expected_ws = vault.workspace();
        let doc_path = editor.before.as_ref().map(|b| b.path.clone());
        editor._preview_task = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let (compiled, resolved_imgs) = cx
                .background_spawn(async move {
                    let compiled = Arc::new(CompiledMarkdown::compile(&text, 0, dark));
                    let mut imgs = BTreeMap::new();
                    if let Some(path) = doc_path {
                        for raw_rel in compiled.image_refs() {
                            if let Some(abs) = vault.resolve_local_image(&path, &raw_rel) {
                                imgs.insert(raw_rel, abs);
                            }
                        }
                    }
                    (compiled, imgs)
                })
                .await;
            let _ = owner.update(cx, |view, cx| {
                if view.workspace_key() != Some(expected_ws) {
                    return;
                }
                if let Some(desk) = &mut view.desk
                    && let Some(ed) = &mut desk.editor
                    && ed.draft_key == draft_key
                {
                    if !resolved_imgs.is_empty() {
                        desk.selected_images.extend(resolved_imgs);
                    }
                    ed.split_preview_doc = Some(compiled);
                    cx.notify();
                }
            });
        }));
    }

    /// 依据编辑器光标前文本动态计算 `[[` 双链补全候选（支持 `#标题` 二级补全）。
    pub(super) fn update_wiki_autocomplete(&mut self, cx: &App) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.mode != EditorMode::Markdown {
            editor.wiki_suggest = None;
            return;
        }
        let text = editor.body.read(cx).value();
        let cursor = editor.body.read(cx).cursor().min(text.len());
        let Some(prefix) = text.get(..cursor) else {
            editor.wiki_suggest = None;
            return;
        };
        let Some(open_pos) = prefix.rfind("[[") else {
            editor.wiki_suggest = None;
            return;
        };
        let between = &prefix[open_pos + 2..];
        if between.contains("]]") || between.contains('\n') || between.len() > 80 {
            editor.wiki_suggest = None;
            return;
        }
        let pages = &self.opened.shelf.library.pages;
        let items: Vec<WikiSuggestItem> = if let Some((doc_part, sec_part)) =
            between.split_once('#')
        {
            let target_id = self
                .opened
                .shelf
                .library
                .resolve_link(None, doc_part.trim())
                .or_else(|| {
                    let needle = doc_part.trim().to_lowercase();
                    pages
                        .values()
                        .find(|p| {
                            p.document.key.id.to_lowercase() == needle
                                || p.document.title.to_lowercase() == needle
                        })
                        .map(|p| p.document.key.id.clone())
                });
            let Some(target_page) = target_id.as_ref().and_then(|id| pages.get(id)) else {
                editor.wiki_suggest = None;
                return;
            };
            let sec_needle = sec_part.trim().to_lowercase();
            target_page
                .document
                .outline
                .iter()
                .filter(|h| sec_needle.is_empty() || h.text.to_lowercase().contains(&sec_needle))
                .take(12)
                .map(|h| WikiSuggestItem {
                    insert_text: format!("{}#{}", doc_part.trim(), h.text),
                    label: h.text.clone(),
                    detail: format!("H{} · {}", h.depth, target_page.document.title),
                })
                .collect()
        } else {
            let needle = between.trim().to_lowercase();
            let mut list: Vec<WikiSuggestItem> = pages
                .values()
                .filter(|p| {
                    if needle.is_empty() {
                        return true;
                    }
                    p.document.title.to_lowercase().contains(&needle)
                        || p.document.key.id.to_lowercase().contains(&needle)
                        || p.path.to_string_lossy().to_lowercase().contains(&needle)
                        || p.document
                            .aliases
                            .iter()
                            .any(|a| a.to_lowercase().contains(&needle))
                })
                .take(12)
                .map(|p| WikiSuggestItem {
                    insert_text: p.document.key.id.clone(),
                    label: p.document.title.clone(),
                    detail: p.document.key.id.clone(),
                })
                .collect();
            list.truncate(12);
            list
        };
        if items.is_empty() {
            editor.wiki_suggest = None;
        } else {
            editor.wiki_suggest = Some(WikiSuggest {
                replace_start: open_pos + 2,
                replace_end: cursor,
                items,
                selected: 0,
            });
        }
    }

    /// 构造轻量链接可达性判定器（零正文读取与摘要分配，仅用于渲染断链波浪下划线）。
    pub(super) fn link_resolved_checker(&self, from_path: Option<PathBuf>) -> LinkResolvedChecker {
        let lib = self.opened.shelf.library.clone();
        Rc::new(move |link: &MarkdownLink| {
            let target = match link {
                MarkdownLink::Wiki { target, .. } => target.as_str(),
                MarkdownLink::Href(url) => {
                    if url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with('#')
                    {
                        return true;
                    }
                    url.split('#').next().unwrap_or("")
                }
            };
            if target.trim().is_empty() {
                return true;
            }
            lib.resolve_link(from_path.as_deref(), target).is_some()
        })
    }

    /// 构造给阅读器/分屏预览使用的双链悬停预览卡片解析器。
    pub(super) fn link_preview_resolver(&self, from_path: Option<PathBuf>) -> LinkPreviewResolver {
        let lib = self.opened.shelf.library.clone();
        Rc::new(move |link: &MarkdownLink| {
            let target = match link {
                MarkdownLink::Wiki { target, .. } => target.as_str(),
                MarkdownLink::Href(url) => {
                    if url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with('#')
                    {
                        return None;
                    }
                    url.split('#').next().unwrap_or("")
                }
            };
            if target.trim().is_empty() {
                return None;
            }
            if let Some(id) = lib.resolve_link(from_path.as_deref(), target)
                && let Some(pg) = lib.pages.get(&id)
            {
                let excerpt = pg
                    .body()
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some(LinkPreviewInfo {
                    title: pg.document.title.clone(),
                    origin_label: pg.document.origin.label().to_owned(),
                    tags: pg.document.tags.iter().take(3).cloned().collect(),
                    excerpt,
                    resolved: true,
                });
            }
            Some(LinkPreviewInfo {
                title: format!("未解析引用：{target}"),
                origin_label: "断链".into(),
                tags: Vec::new(),
                excerpt: "当前文档库中未找到匹配文档，可在右栏「体检」创建目标。".into(),
                resolved: false,
            })
        })
    }

    /// 构造安全本地图片路径解析器（仅读取异步预热后的内存缓存，绝不阻塞渲染线程）。
    pub(super) fn image_resolver(&self, _doc_path: PathBuf) -> ImageResolver {
        let cache = self.selected_images.clone();
        Rc::new(move |raw_rel: &str| cache.get(raw_rel).cloned())
    }

    /// 判断当前选中文档是否尚待异步预热磁盘路径与本地图片映射。
    pub(super) fn needs_selected_assets(&self) -> bool {
        self.selected_meta_key.is_none() && self.page().is_some()
    }

    /// 后台预热当前选中文档的 `CompiledMarkdown` 或脚本高亮行缓存（不在 render 阶段解析）。
    pub(super) fn warm_selected(&mut self, dark: bool) {
        let Some(page) = self.page().cloned() else {
            return;
        };
        if page.document.format.is_markdown() {
            let _ = self.compiled_for_page(&page, dark);
        } else {
            let _ = self.script_lines_for_page(&page, dark);
        }
    }

    /// 当外部工具（如 MCP）写入了当前正在编辑的文档或后台草稿缓冲时，标记 `disk_changed` 以便弹窗合并而非静默覆盖。
    pub(super) fn flag_disk_changed_for_paths(&mut self, paths: &[String]) -> bool {
        let mut hit_any = false;
        let check = |ed: &mut Editor| {
            let Some(orig) = ed.before.as_ref() else {
                return false;
            };
            let orig_rel = orig.path.display().to_string();
            let hit = paths.is_empty() || paths.iter().any(|p| p == &orig_rel);
            if hit && !ed.disk_changed {
                ed.disk_changed = true;
                return true;
            }
            false
        };
        if let Some(ed) = self.editor.as_mut()
            && check(ed)
        {
            hit_any = true;
        }
        for ed in self.draft_buffers.values_mut() {
            if check(ed) {
                hit_any = true;
            }
        }
        hit_any
    }

    /// 跳转到指定标题 slug（分屏态滚右侧预览，阅读态滚正文画布）。
    pub(super) fn scroll_to_heading(&mut self, slug: &str, dark: bool) {
        if let Some(ed) = &self.editor
            && ed.view_mode == DocViewMode::Split
            && let Some(compiled) = &ed.split_preview_doc
            && let Some(&idx) = compiled.doc.heading_blocks.get(slug)
        {
            self.highlight_slug = Some(slug.to_owned());
            self.preview_scroll.scroll_to_top_of_item(idx);
            return;
        }
        let Some(page) = self.page().cloned() else {
            return;
        };
        let compiled = self.compiled_for_page(&page, dark);
        if let Some(&idx) = compiled.doc.heading_blocks.get(slug) {
            self.highlight_slug = Some(slug.to_owned());
            self.body_scroll.scroll_to_top_of_item(idx);
        }
    }

    /// 分屏模式下将左侧编辑器光标行号同步到右侧预览块。
    pub(super) fn sync_split_scroll(&mut self, cx: &App) {
        let Some(ed) = &self.editor else { return };
        if ed.view_mode != DocViewMode::Split {
            return;
        }
        let cursor_line = ed.body.read(cx).cursor_position().line as usize + 1;
        if cursor_line == self.last_synced_line {
            return;
        }
        if let Some(doc) = &ed.split_preview_doc
            && let Some(block_idx) = doc.block_for_line(cursor_line)
        {
            self.last_synced_line = cursor_line;
            self.preview_scroll.scroll_to_top_of_item(block_idx);
        }
    }

    /// 返回当前文档库根目录路径。
    pub(super) fn vault_root(&self) -> PathBuf {
        self.opened.vault.root().to_path_buf()
    }

    /// 返回 `(可见篇数, 总篇数, 标签筛选数, 当前选中文档摘要(文件名, 格式徽章, 行数))`。
    pub(super) fn status_metrics(&self) -> (usize, usize, usize, Option<(String, String, usize)>) {
        let sel = self.page().map(|p| {
            let fname = p
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&p.document.title)
                .to_owned();
            let fmt = if p.document.format.is_markdown() {
                "MD".to_owned()
            } else {
                p.document.format.badge_label().to_owned()
            };
            let lines = p.raw.lines().count();
            (fname, fmt, lines)
        });
        (
            self.visible.len(),
            self.opened.shelf.library.pages.len(),
            self.tag_filters.len(),
            sel,
        )
    }

    /// 清空全部标签筛选条件并刷新列表。
    pub(super) fn clear_tag_filters(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.tag_filters.clear();
        self.filter(cx);
    }

    /// 返回当前已加载文档库中适合总览展示的最多 8 条需求/文档摘要（含业务标签）。
    pub(super) fn recent_pages(&self) -> Vec<(String, String, String, Vec<String>, bool)> {
        let mut reqs: Vec<(String, String, String, Vec<String>, bool)> = self
            .opened
            .shelf
            .library
            .pages
            .values()
            .filter(|pg| pg.document.kind == Kind::Requirement)
            .map(|pg| {
                let st = pg.document.state.clone().unwrap_or_else(|| "new".into());
                (
                    pg.document.key.id.clone(),
                    pg.document.title.clone(),
                    st,
                    pg.document.tags.clone(),
                    true,
                )
            })
            .collect();
        reqs.sort_by(|a, b| b.0.cmp(&a.0));
        if reqs.len() < 8 {
            for pg in self
                .opened
                .shelf
                .library
                .pages
                .values()
                .filter(|pg| pg.document.kind != Kind::Requirement)
                .take(8 - reqs.len())
            {
                let st = match pg.document.kind {
                    Kind::Knowledge => "知识",
                    Kind::Project => "项目",
                    Kind::Requirement => "需求",
                };
                reqs.push((
                    pg.document.key.id.clone(),
                    pg.document.title.clone(),
                    st.into(),
                    pg.document.tags.clone(),
                    false,
                ));
            }
        }
        reqs.truncate(8);
        reqs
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
        let layout = self.opened.vault.layout();
        self.tree_rows = build_doc_tree(
            &self.visible,
            &self.opened.shelf.library.pages,
            &vault_name,
            self.grouping,
            &self.folded,
            searching,
            layout,
            self.show_hidden,
        );
    }

    /// 查找文档 ID 在当前扁平 `tree_rows` 中的行索引。
    fn doc_row_index(&self, id: &str) -> Option<usize> {
        self.tree_rows
            .iter()
            .position(|row| matches!(row, DocTreeRow::Doc { id: row_id, .. } if row_id == id))
    }

    /// 记录阅读历史，避免重复压栈并限制容量。
    fn push_history(&mut self, next_id: &str) {
        if let Some(prev) = self.selected.as_deref()
            && prev != next_id
        {
            if self.back_stack.last().map(String::as_str) != Some(prev) {
                self.back_stack.push(prev.to_owned());
                if self.back_stack.len() > 64 {
                    self.back_stack.remove(0);
                }
            }
            self.forward_stack.clear();
        }
    }

    /// 展开目标文档所属根组及全部祖先目录（兼容额外目录、隐藏目录与 Compact Folders 合并键）。
    fn unfold_ancestors(&mut self, id: &str, cx: &App) {
        let Some(page) = self.opened.shelf.library.pages.get(id) else {
            return;
        };
        let layout = self.opened.vault.layout();
        let (root_key, rel) = if let Some((extra_id, rest)) = parse_extra_path(&page.path) {
            if layout.extra_dir(extra_id).is_some_and(|d| !d.visible) {
                self.show_hidden = true;
            }
            (format!("@root:extra:{extra_id}"), rest)
        } else if page.document.kind == Kind::Project {
            (
                "@root:project".to_owned(),
                strip_project_prefix(&page.path).unwrap_or(&page.path),
            )
        } else {
            if layout.is_hidden_path(&page.path.to_string_lossy()) {
                self.show_hidden = true;
            }
            ("@root:vault".to_owned(), page.path.as_path())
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
        let semantic_group = match page.document.origin {
            gitspace_domain::documents::DocOrigin::VaultKnowledge => "@group:knowledge",
            gitspace_domain::documents::DocOrigin::VaultRequirement
            | gitspace_domain::documents::DocOrigin::VaultSessionArtifact { .. } => {
                "@group:requirements"
            }
            gitspace_domain::documents::DocOrigin::ExtraDir { .. } => "@group:extra",
            gitspace_domain::documents::DocOrigin::ProjectReadOnly { .. } => "@group:project",
        };
        let sem_prefix = format!("{semantic_group}/");
        self.folded.retain(|key| {
            if key == &root_key || key == semantic_group {
                return false;
            }
            if let Some(sub) = key
                .strip_prefix(&prefix)
                .or_else(|| key.strip_prefix(&sem_prefix))
                && !parent_rel.is_empty()
                && (parent_rel == sub || parent_rel.starts_with(&format!("{sub}/")))
            {
                return false;
            }
            true
        });
        self.rebuild_tree(cx);
    }

    /// 获取文档所属需求 ID 及目录相对路径（需求本身或其子文档/脚本）。
    pub(super) fn owner_req_dir(&self, page: &Page) -> Option<(String, PathBuf)> {
        if page.document.kind == Kind::Requirement {
            let dir = page.path.parent()?.to_path_buf();
            return Some((page.document.key.id.clone(), dir));
        }
        if let Some(req_id) = &page.document.owner_requirement {
            if let Some(req_page) = self.opened.shelf.library.pages.get(req_id)
                && let Some(dir) = req_page.path.parent()
            {
                return Some((req_id.clone(), dir.to_path_buf()));
            }
            if let Some(dir) = page.path.parent() {
                return Some((req_id.clone(), dir.to_path_buf()));
            }
        }
        None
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
                "磁盘内容已改变 · 可打开块级合并裁决，原文尚未替换".into()
            } else if editor.disk_changed {
                "磁盘已被外部修改 · 建议核对差异后再保存".into()
            } else {
                self.autosave_status
                    .clone()
                    .unwrap_or_else(|| "本地编辑中 · ⌘S 显式保存落盘".into())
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

    /// 统计当前文档库全部业务标签词频并裁剪失效筛选键。
    pub(super) fn refresh_available_tags(&mut self) {
        let mut tag_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for p in self.opened.shelf.library.pages.values() {
            for tag in &p.document.tags {
                let norm = tag.to_lowercase();
                tag_counts
                    .entry(norm)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
        }
        let mut available: Vec<(String, usize)> = tag_counts.into_values().collect();
        available.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.available_tags = available;
        let valid: BTreeSet<String> = self
            .available_tags
            .iter()
            .map(|(t, _)| t.to_lowercase())
            .collect();
        self.tag_filters.retain(|k| valid.contains(k));
    }

    /// 判断文档是否满足当前多选标签筛选条件。
    pub(super) fn matches_tags(&self, page: &Page) -> bool {
        if self.tag_filters.is_empty() {
            return true;
        }
        if self.tag_match_all {
            self.tag_filters
                .iter()
                .all(|want| page.document.tags.iter().any(|t| t.to_lowercase() == *want))
        } else {
            page.document
                .tags
                .iter()
                .any(|t| self.tag_filters.contains(&t.to_lowercase()))
        }
    }

    /// 搜索只改变可见集合，外部更新后优先保留同一 ID 的选择。
    fn display(&mut self, rows: Vec<String>, fallback: bool, cx: &App) {
        self.refresh_available_tags();
        let filter = self.doc_filter;
        let pages = &self.opened.shelf.library.pages;
        let filtered: Vec<String> = rows
            .into_iter()
            .filter(|id| {
                pages
                    .get(id)
                    .is_some_and(|p| filter.matches(p) && self.matches_tags(p))
            })
            .collect();
        self.visible = filtered;
        self.fallback = fallback;
        self.rebuild_tree(cx);
        if !self
            .selected
            .as_ref()
            .is_some_and(|id| self.visible.contains(id))
        {
            self.selected = self
                .tree_rows
                .iter()
                .find_map(|row| match row {
                    DocTreeRow::Doc { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .or_else(|| self.visible.first().cloned());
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

    /// 搜索与监听可交错，旧查询由任务句柄取消，结果再核对快照和输入（保留 FTS5 排序切片）。
    pub(super) fn filter(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.query = None;
        let query = self.search.read(cx).value();
        let shelf = self.opened.shelf.clone();
        if query.trim().is_empty() {
            self.search_hits.clear();
            self.display(shelf.library.pages.keys().cloned().collect(), false, cx);
            cx.notify();
            return;
        }
        // 新快照已经排除删除或重号项，检索返回前也不能保留失效的列表行。
        self.visible
            .retain(|id| shelf.library.pages.contains_key(id));
        self.rebuild_tree(cx);
        let vault = self.opened.vault.clone();
        let filter = self.doc_filter;
        let tag_filter = (self.tag_filters.len() == 1)
            .then(|| self.tag_filters.iter().next().cloned())
            .flatten();
        self.query = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let needle = query.trim().to_owned();
            let snapshot = shelf.clone();
            let req = SearchQuery {
                text: needle,
                kind: match filter {
                    DocFilter::Requirements => Some(Kind::Requirement),
                    DocFilter::Knowledge => Some(Kind::Knowledge),
                    DocFilter::Project => Some(Kind::Project),
                    DocFilter::All | DocFilter::Scripts => None,
                },
                format: (filter == DocFilter::Scripts).then(|| "script".into()),
                tag: tag_filter,
                section_mode: true,
                limit: 80,
                ..SearchQuery::default()
            };
            let found = cx
                .background_spawn(async move { vault.search_ranked(&snapshot, &req) })
                .await;
            let _ = owner.update(cx, |view, cx| {
                let Some(desk) = &mut view.desk else { return };
                if !Arc::ptr_eq(&desk.opened.shelf, &shelf) || desk.search.read(cx).value() != query
                {
                    return;
                }
                match found {
                    Ok((hits, fallback)) => {
                        let mut seen = BTreeSet::new();
                        let rows: Vec<String> = hits
                            .iter()
                            .filter(|h| seen.insert(h.doc_id.clone()))
                            .map(|h| h.doc_id.clone())
                            .collect();
                        desk.search_hits = hits;
                        desk.display(rows, fallback, cx);
                    }
                    Err(e) => desk.frozen = Some(e.to_string()),
                }
                cx.notify();
            });
        }));
    }
}

impl WorkspacePreview {
    /// 拦截关窗、后台覆盖与外置写盘等可能丢失草稿的入口（含全部后台草稿缓冲）。
    pub(super) fn editing(&self) -> bool {
        self.desk
            .as_ref()
            .is_some_and(|d| d.editor.is_some() || !d.draft_buffers.is_empty() || d.code.is_some())
            || self.editing_work()
    }

    /// 仅判断当前是否存在正在打开的文档/源码编辑器（后台暂存草稿不阻断阅读与切页）。
    pub(super) fn has_active_doc_editor(&self) -> bool {
        self.desk
            .as_ref()
            .is_some_and(|d| d.editor.is_some() || d.code.is_some())
    }

    /// 登记、策略预览和保存各自独占窗口；后台暂存草稿仍允许在工作区内切换视图。
    pub(super) fn may_switch_view(&self) -> bool {
        self.session.profile.is_some()
            && self.selection.is_none()
            && self.policy.is_none()
            && !self.busy()
            && !self.has_active_doc_editor()
            && !self.editing_work()
    }

    /// 从其他视图跳转至「文档」页并定位到指定文档 ID（若存在该文档草稿缓冲则自动恢复）。
    pub(super) fn open_document_by_id(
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
                desk.body_scroll.set_offset(point(px(0.), px(0.)));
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
    pub(super) fn jump_internal_target(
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
    pub(super) fn toggle_hidden_dir(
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
    pub(super) fn open_new_session_doc_from_work(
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
    pub(super) fn go_back_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn go_forward_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn focus_desk_doc(desk: &mut Desk, id: &str, window: &mut Window, cx: &mut App) {
        if let Some(target_page) = desk.opened.shelf.library.pages.get(id)
            && !desk.doc_filter.matches(target_page)
        {
            desk.doc_filter = DocFilter::All;
        }
        desk.highlight_slug = None;
        desk.selected = Some(id.to_owned());
        desk.body_scroll.set_offset(point(px(0.), px(0.)));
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
    pub(super) fn open_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn subscribe_editor_body(body: &Entity<EditorState>, cx: &mut Context<Self>) -> Subscription {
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
    fn subscribe_editor_raw(raw: &Entity<EditorState>, cx: &mut Context<Self>) -> Subscription {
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
    pub(super) fn subscribe_editor_meta(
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
    pub(super) fn resume_stashed_draft(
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
    pub(super) fn apply_wiki_completion(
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
    pub(super) fn handle_editor_paste(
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
                                d.selected_images.insert(rel_ref, abs_path);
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
    pub(super) fn ensure_selected_assets(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let dark = cx.theme().is_dark();
        let (vault, desk_gen, meta_key, page, refs) = {
            let Some(desk) = &mut self.desk else { return };
            let Some(page) = desk.page().cloned() else {
                desk.selected_meta_key = None;
                desk.selected_disk_path = None;
                desk.selected_images.clear();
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
                    images.insert(raw_rel, abs);
                }
            }
            (disk_path, images)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let (disk_path, images) = task.await;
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
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 异步预热需求目录附件元数据，杜绝在 `reader_panel()` 渲染路径同步读盘。
    pub(super) fn ensure_req_artifacts(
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
    pub(super) fn switch_view_mode(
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
        if !page.document.format.is_markdown() && mode == DocViewMode::Split {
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
    fn monitor(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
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
                    autosave_in_flight: false,
                    autosave_own_revision: false,
                    autosave_gen: 0,
                    pending_draft_sync: false,
                    last_dark: Some(cx.theme().is_dark()),
                    selected_images: BTreeMap::new(),
                    selected_disk_path: None,
                    selected_meta_key: None,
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
    pub(super) fn hot_reload_desk_vault(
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
    pub(super) fn refresh_documents(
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
    fn start_editor(&mut self, new: Option<Kind>, window: &mut Window, cx: &mut Context<Self>) {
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
    fn start_editor_with_mode(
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
            .is_some_and(|p| !p.document.format.is_markdown());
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
    pub(super) fn start_new_file_editor(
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
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                            .resolve(".", &Evidence::default(), None, &[])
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
    fn discard_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn start_new_knowledge_prefilled(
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
    pub(super) fn toggle_doc_sidebar(&mut self, cx: &mut Context<Self>) {
        if let Some(desk) = &mut self.desk {
            desk.sidebar_visible = !desk.sidebar_visible;
            self.ui_state.doc_sidebar_visible = Some(desk.sidebar_visible);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// `⌘E`：在「阅读」与「分屏」之间快捷切换（脚本文档改为「阅读 ↔ 源码」）。
    pub(super) fn doc_toggle_split(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view != PrimaryView::Documents || w.has_active_dialog(cx) {
            return;
        }
        let is_script = self
            .desk
            .as_ref()
            .and_then(|d| d.page())
            .is_some_and(|p| !p.document.format.is_markdown());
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
    pub(super) fn doc_cycle_mode(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view != PrimaryView::Documents || w.has_active_dialog(cx) {
            return;
        }
        let is_script = self
            .desk
            .as_ref()
            .and_then(|d| d.page())
            .is_some_and(|p| !p.document.format.is_markdown());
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
    pub(super) fn doc_save_active(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents
            && !w.has_active_dialog(cx)
            && self.desk.as_ref().is_some_and(|d| d.editor.is_some())
        {
            self.save_editor(w, cx);
        }
    }

    /// `⌘N`：仅在文档视图下新建知识文档。
    pub(super) fn doc_new_knowledge(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents && !w.has_active_dialog(cx) {
            self.start_editor(Some(Kind::Knowledge), w, cx);
        }
    }

    /// `⌘[`：文档视图后退。
    pub(super) fn doc_nav_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents && !w.has_active_dialog(cx) {
            self.go_back_document(w, cx);
        }
    }

    /// `⌘]`：文档视图前进。
    pub(super) fn doc_nav_forward(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active_view == PrimaryView::Documents && !w.has_active_dialog(cx) {
            self.go_forward_document(w, cx);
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
        let layout = Layout::default();
        let rows = build_doc_tree(
            &visible,
            &pages,
            "knowledge",
            DocTreeGrouping::Physical,
            &BTreeSet::new(),
            false,
            &layout,
            false,
        );

        assert!(matches!(
            rows.first(),
            Some(DocTreeRow::Dir { name, root_kind: Some(Kind::Knowledge), .. })
                if name.starts_with("文档库")
        ));
        assert!(rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Dir { name, .. } if name == "需求/2026"
        )));
        // 默认 always_show_folder=true 时保留需求目录节点，支持放置数字前缀会话文档。
        assert!(rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Dir { name, req_id: Some(req_id), .. }
                if name.contains("REQ-1__") && req_id == "REQ-1"
        )));
        assert!(rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, depth: 3 } if id == "REQ-1"
        )));

        // 关闭 always_show_folder 后，单文件原生需求目录提升至年份层。
        let mut hoisted_layout = Layout::default();
        hoisted_layout.session_docs.always_show_folder = false;
        let hoisted_rows = build_doc_tree(
            &visible,
            &pages,
            "knowledge",
            DocTreeGrouping::Physical,
            &BTreeSet::new(),
            false,
            &hoisted_layout,
            false,
        );
        assert!(!hoisted_rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Dir { name, .. } if name.contains("REQ-1__")
        )));
        assert!(hoisted_rows.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, depth: 2 } if id == "REQ-1"
        )));

        // 折叠项目根后文档隐藏；搜索态下自动忽略折叠并显示命中项。
        let folded = BTreeSet::from(["@root:project".to_owned()]);
        let collapsed = build_doc_tree(
            &visible,
            &pages,
            "knowledge",
            DocTreeGrouping::Physical,
            &folded,
            false,
            &layout,
            false,
        );
        assert!(!collapsed.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, .. } if id == &arch.document.key.id
        )));
        let searched = build_doc_tree(
            &visible,
            &pages,
            "knowledge",
            DocTreeGrouping::Physical,
            &folded,
            true,
            &layout,
            false,
        );
        assert!(searched.iter().any(|r| matches!(
            r,
            DocTreeRow::Doc { id, .. } if id == &arch.document.key.id
        )));

        // 验证语义四组模式（决策 2A）：知识库 / 需求文档 / 项目与架构。
        let semantic_rows = build_doc_tree(
            &visible,
            &pages,
            "knowledge",
            DocTreeGrouping::Semantic,
            &BTreeSet::new(),
            false,
            &layout,
            false,
        );
        let group_names: Vec<&str> = semantic_rows
            .iter()
            .filter_map(|r| match r {
                DocTreeRow::Dir { name, depth: 0, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(group_names, vec!["知识库", "需求文档", "项目与架构"]);
        Ok(())
    }
}
