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
    render_compact_markdown_excerpt, render_compiled_block_at, render_compiled_blocks,
    render_compiled_markdown_with_images,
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
    Images,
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
            Self::Images => "图片",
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
            Self::Scripts => page.document.format.is_script(),
            Self::Images => page.document.format.is_image(),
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
pub(super) struct DocNode {
    dirs: BTreeMap<String, DocNode>,
    files: Vec<(PathBuf, String)>,
}

impl DocNode {
    pub(super) fn count(&self) -> usize {
        self.files.len() + self.dirs.values().map(DocNode::count).sum::<usize>()
    }

    pub(super) fn is_hoistable_req(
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

    pub(super) fn detect_req_id(&self, pages: &BTreeMap<String, Arc<Page>>) -> Option<String> {
        self.files.iter().find_map(|(_, id)| {
            pages
                .get(id)
                .filter(|p| p.document.kind == Kind::Requirement)
                .map(|p| p.document.key.id.clone())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn flatten(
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
    pub(super) fn open(vault: LocalVault) -> io::Result<Outcome> {
        Self::open_cancellable(vault, None, &gitspace_workspace::CancelToken::new())
    }

    /// 可取消的文档库打开流程，支持跨视图复用同工作区 `Shelf` 缓存。
    pub(super) fn open_cancellable(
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
pub(super) struct Editor {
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

    pub(super) fn peek(&self, key: &(String, String, bool)) -> Option<&V> {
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

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&(String, String, bool)) -> bool) {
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

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

pub(super) type LocalGraphCache = std::cell::RefCell<
    Option<(
        (u64, String, usize),
        gitspace_application::documents::LocalGraph,
    )>,
>;
pub(super) type BrokenLinkCache = std::cell::RefCell<(u64, bool, BTreeMap<String, Option<String>>)>;

mod desk;
mod handlers;
#[cfg(test)]
mod tests;
pub(in crate::preview) use desk::Desk;
