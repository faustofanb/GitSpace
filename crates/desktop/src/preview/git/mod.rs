//! 单仓 Git。原生页面持有不可变快照，后台查询只使用已登记身份和完整对象。

pub(in crate::preview) mod checkpoints;
pub(in crate::preview) mod commands;
pub(super) mod diff;
mod diff_selection;
mod file_menu;
mod refs;
pub(in crate::preview) mod syntax;
mod view;
use super::*;
use crate::preview::cache::{CachedPatch, FilesKey};
use crate::repositories::head;
use diff::Patch;
use gitspace_application::history::HistoryReader;
use gitspace_domain::history::Side;
use gitspace_domain::{
    CheckoutIdentity,
    history::{
        Change, Commit, ConflictView, FilteredLane, FullHistorySearch, GitAction, GraphState,
        History, HistorySearch, Intent, Lane as GraphLane, LineOrigin, Oid, filtered_lanes,
    },
};
use gitspace_workspace::ActionPlan;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu};
use gpui_kit::component::spinner::Spinner;
pub(super) use refs::DEFAULT_REF_GROUPS;
use refs::{Navigator, TreeRow, tree_with_prefs};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;
pub(super) use view::change_text;
use view::{FileEntry, Layout, build_path_tree};

pub(super) const MAX_CACHED_REPO_TABS: usize = 6;

/// 提交行上的结构化引用徽标类型，用于区分当前分支、工作树、本地、标签与远端样式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RefBadgeKind {
    /// 当前检出 HEAD 指向的本地分支。
    CurrentBranch,
    /// 其他工作树检出的分支。
    WorktreeBranch,
    /// 普通本地分支（`refs/heads/*`）。
    LocalBranch,
    /// 标签（`refs/tags/*`）。
    Tag,
    /// 远端跟踪分支（`refs/remotes/*`）。
    RemoteBranch,
}

/// 提交行展示的单条引用徽标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RefBadge {
    /// 引用分类。
    pub(super) kind: RefBadgeKind,
    /// 短名称标签。
    pub(super) label: String,
}

/// 全仓历史检索结果状态（独立于分页拓扑快照）。
#[derive(Clone, Debug)]
pub(super) struct FullSearchState {
    pub(super) mode: FullHistorySearch,
    pub(super) term: String,
    pub(super) commits: Vec<Commit>,
    pub(super) truncated: bool,
    pub(super) selected: Option<usize>,
}

/// 预计算的目录批量操作路径集合（单次 O(N) 树遍历自底向上聚合）。
#[derive(Clone, Debug, Default)]
pub(super) struct DirBatchPaths {
    pub(super) all: Vec<PathBuf>,
    pub(super) tracked: Vec<PathBuf>,
    pub(super) untracked: Vec<PathBuf>,
}

/// 虚拟化「工作区变更」列表的单行模型（统一高度 28px）。
#[derive(Clone, Debug)]
pub(super) enum ChangesRow {
    SectionHeader {
        staged: bool,
        count: usize,
        all_count: usize,
        folded: bool,
    },
    GeneratedHeader {
        count: usize,
        all_count: usize,
        folded: bool,
    },
    EmptyHint(&'static str),
    Dir {
        prefix: &'static str,
        store_key: String,
        name: String,
        depth: usize,
        count: usize,
        folded: bool,
        paths: Arc<DirBatchPaths>,
    },
    File {
        orig_idx: usize,
        depth: usize,
    },
}

/// 已缓存的「工作区变更」显示模型。
pub(super) struct ChangesDisplayModel {
    pub(super) rows: Vec<ChangesRow>,
    pub(super) visible_order: Arc<Vec<usize>>,
    pub(super) all_dir_keys: Arc<Vec<String>>,
    pub(super) all_staged_count: usize,
    pub(super) all_generated_count: usize,
    pub(super) generated_paths: Arc<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangesCacheKey {
    category: gitspace_domain::history::ReviewFilter,
    files_version: u64,
    filter: String,
    tree_mode: bool,
    staged_folded: bool,
    unstaged_folded: bool,
    generated_folded: bool,
    folded_version: u64,
}

pub(super) struct ChangesRowsCache {
    key: ChangesCacheKey,
    model: Arc<ChangesDisplayModel>,
}

/// 单次 O(N) 构建目录树与各目录批量操作路径（避免渲染期 O(D·N) 前缀扫描）。
pub(super) fn build_changes_tree_rows(
    prefix: &'static str,
    items: &[(usize, &Change)],
    folded_dirs: &BTreeSet<String>,
    all_dir_keys: &mut Vec<String>,
    out: &mut Vec<ChangesRow>,
) {
    #[derive(Default)]
    struct Node {
        dirs: BTreeMap<String, Node>,
        files: Vec<usize>,
        all: Vec<PathBuf>,
        tracked: Vec<PathBuf>,
        untracked: Vec<PathBuf>,
    }
    impl Node {
        fn total_files(&self) -> usize {
            self.files.len() + self.dirs.values().map(Node::total_files).sum::<usize>()
        }
        fn flatten(
            &self,
            prefix: &'static str,
            dir_prefix: &str,
            depth: usize,
            folded_dirs: &BTreeSet<String>,
            all_dir_keys: &mut Vec<String>,
            out: &mut Vec<ChangesRow>,
        ) {
            for (name, child) in &self.dirs {
                let mut compact_name = name.clone();
                let mut node = child;
                while node.files.is_empty() && node.dirs.len() == 1 {
                    let Some((sub_name, sub_node)) = node.dirs.iter().next() else {
                        break;
                    };
                    compact_name.push('/');
                    compact_name.push_str(sub_name);
                    node = sub_node;
                }
                let key = if dir_prefix.is_empty() {
                    compact_name.clone()
                } else {
                    format!("{dir_prefix}/{compact_name}")
                };
                let store_key = format!("{prefix}{key}");
                all_dir_keys.push(store_key.clone());
                let is_folded = folded_dirs.contains(&store_key);
                let count = node.total_files();
                out.push(ChangesRow::Dir {
                    prefix,
                    store_key,
                    name: compact_name,
                    depth,
                    count,
                    folded: is_folded,
                    paths: Arc::new(DirBatchPaths {
                        all: node.all.clone(),
                        tracked: node.tracked.clone(),
                        untracked: node.untracked.clone(),
                    }),
                });
                if !is_folded {
                    node.flatten(prefix, &key, depth + 1, folded_dirs, all_dir_keys, out);
                }
            }
            for &orig_idx in &self.files {
                out.push(ChangesRow::File { orig_idx, depth });
            }
        }
    }
    let mut root = Node::default();
    for &(orig_idx, ch) in items {
        let mut cursor = &mut root;
        let mut trail: Vec<String> = Vec::new();
        if let Some(parent) = ch.path.parent() {
            for part in parent.components() {
                let seg = part.as_os_str().to_string_lossy().into_owned();
                if !seg.is_empty() && seg != "." {
                    trail.push(seg);
                }
            }
        }
        for seg in &trail {
            cursor = cursor.dirs.entry(seg.clone()).or_default();
            if ch.side != Side::Conflict {
                cursor.all.push(ch.path.clone());
            }
            if ch.side == Side::Working {
                cursor.tracked.push(ch.path.clone());
            } else if ch.side == Side::New {
                cursor.untracked.push(ch.path.clone());
            }
        }
        cursor.files.push(orig_idx);
    }
    root.flatten(prefix, "", 0, folded_dirs, all_dir_keys, out);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RepoFilesCacheKey {
    filtered_version: u64,
    folded_version: u64,
    file_tree_mode: bool,
    searching: bool,
}

pub(super) struct RepoFilesEntriesCache {
    key: RepoFilesCacheKey,
    entries: Arc<Vec<FileEntry>>,
}

/// 单文件完整提交历史视图状态（基于 `git log --follow`）。
#[derive(Clone, Debug)]
pub(super) struct FileHistoryState {
    path: PathBuf,
    commits: Vec<Commit>,
    selected: Option<usize>,
    loading: bool,
}

/// 预计算的作者统计表，避免在渲染线程每次打开下拉菜单都全量扫描提交列表。
pub(super) fn compute_authors(
    commits: &[gitspace_domain::history::Commit],
) -> Arc<Vec<(String, usize)>> {
    let mut names = BTreeMap::<String, usize>::new();
    for c in commits {
        *names.entry(c.author.clone()).or_insert(0) += 1;
    }
    Arc::new(names.into_iter().collect())
}

/// 按提交或引用构造轻量页签去重键。
pub(super) fn anchors_key(anchors: &[Anchor]) -> String {
    anchors
        .iter()
        .map(|a| format!("{}={}", a.name, a.oid.as_str()))
        .collect::<Vec<_>>()
        .join(",")
}

/// 同一提交可由多条引用指向。刷新时同时校验来源和对象。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Anchor {
    name: String,
    oid: Oid,
}

/// 换仓清空过滤与分页，翻页坚持原引用。
#[derive(Clone)]
pub(super) struct Query {
    pub(super) checkout: CheckoutIdentity,
    anchors: Vec<Anchor>,
    /// 刷新或重开仓库时待按当前引用重新解析 OID 的引用名列表（白名单模式）。
    pub(super) pending_anchor_names: Vec<String>,
    /// 隐藏的引用全名集合（黑名单模式，与白名单互斥；新分支默认可见）。
    pub(super) excluded_ref_names: BTreeSet<String>,
    limit: usize,
}

impl Query {
    /// 首屏按用户偏好页大小读取最近一页完整拓扑。
    #[cfg(test)]
    pub(super) fn new(checkout: CheckoutIdentity) -> Self {
        Self::with_limit(checkout, 200)
    }

    /// 以指定首页条数创建查询（钳制在 50..=1000）。
    pub(super) fn with_limit(checkout: CheckoutIdentity, limit: usize) -> Self {
        Self {
            checkout,
            anchors: vec![],
            pending_anchor_names: vec![],
            excluded_ref_names: BTreeSet::new(),
            limit: limit.clamp(50, 1000),
        }
    }

    /// 刷新或执行写操作后构造新查询：保留当前显隐筛选模式与页大小，丢弃旧 OID 待后台重新解析。
    pub(super) fn for_refresh(&self) -> Self {
        if !self.excluded_ref_names.is_empty() {
            return Self {
                checkout: self.checkout.clone(),
                anchors: vec![],
                pending_anchor_names: vec![],
                excluded_ref_names: self.excluded_ref_names.clone(),
                limit: self.limit,
            };
        }
        let names = if !self.pending_anchor_names.is_empty() {
            self.pending_anchor_names.clone()
        } else {
            self.anchors.iter().map(|a| a.name.clone()).collect()
        };
        Self {
            checkout: self.checkout.clone(),
            anchors: vec![],
            pending_anchor_names: names,
            excluded_ref_names: BTreeSet::new(),
            limit: self.limit,
        }
    }

    /// 当前筛选身份（`(是否为黑名单模式, 引用名集合)`，不随提交 OID 移动而变化）。
    pub(super) fn filter_identity(&self) -> (bool, BTreeSet<&str>) {
        if !self.excluded_ref_names.is_empty() {
            (
                true,
                self.excluded_ref_names.iter().map(String::as_str).collect(),
            )
        } else if !self.pending_anchor_names.is_empty() {
            (
                false,
                self.pending_anchor_names
                    .iter()
                    .map(String::as_str)
                    .collect(),
            )
        } else {
            (
                false,
                self.anchors.iter().map(|a| a.name.as_str()).collect(),
            )
        }
    }

    /// 读取去重键：区分黑名单、待解析白名单与已解析锚点。
    pub(super) fn dedup_anchor_key(&self) -> String {
        if !self.excluded_ref_names.is_empty() {
            let joined = self
                .excluded_ref_names
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(",");
            format!("exclude:{joined}")
        } else if !self.pending_anchor_names.is_empty() {
            self.pending_anchor_names.join(",")
        } else {
            anchors_key(&self.anchors)
        }
    }

    /// 按最新本地引用解析黑名单或待解析白名单，消除多处重复的引用展开逻辑。
    pub(super) fn resolve(&mut self, reader: &LocalWorkspace) -> io::Result<()> {
        if !self.excluded_ref_names.is_empty() {
            let (kept, actually_excluded) =
                reader.resolve_all_refs_excluding(&self.checkout, &self.excluded_ref_names)?;
            self.pending_anchor_names.clear();
            if actually_excluded && !kept.is_empty() {
                self.anchors = kept
                    .into_iter()
                    .map(|(name, oid)| Anchor { name, oid })
                    .collect();
            } else {
                self.anchors.clear();
            }
        } else if !self.pending_anchor_names.is_empty() {
            let resolved =
                reader.resolve_ref_anchors(&self.checkout, &self.pending_anchor_names)?;
            self.anchors = resolved
                .into_iter()
                .map(|(name, oid)| Anchor { name, oid })
                .collect();
            self.pending_anchor_names.clear();
        }
        Ok(())
    }

    /// 多个引用可以指向同一提交。显示名称分别保留，传给 Git 的对象去重。
    pub(super) fn tips(&self) -> Vec<Oid> {
        self.anchors
            .iter()
            .map(|a| a.oid.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// 刷新时核实每条引用名及其对象，拒绝悄悄替换为同名新目标。
    pub(super) fn validate(&self, h: &History) -> io::Result<()> {
        if self.anchors.iter().any(|a| {
            !h.refs
                .iter()
                .any(|r| r.name == a.name && r.commit.as_ref() == Some(&a.oid))
                && !h
                    .reflog
                    .iter()
                    .chain(&h.stashes)
                    .any(|r| r.selector == a.name && r.oid == a.oid)
        }) {
            return Err(io::Error::other("引用位置已变，请从「所有引用」刷新"));
        }
        Ok(())
    }
}

/// 关联选择，切换提交或父对象时一次更换路径和补丁。
pub(super) type FileTreeCache = RefCell<Option<(u64, BTreeSet<String>, Rc<Vec<FileEntry>>)>>;

#[derive(Default)]
pub(super) struct Details {
    commit: Option<usize>,
    parent: usize,
    files: Vec<Change>,
    files_version: u64,
    /// 提交变更目录树缓存（键：`(files_version, folded_dirs)`），避免每帧重建树。
    file_tree_cache: FileTreeCache,
    row: Option<usize>,
    pub(in crate::preview) patch: Patch,
    compare: Option<(Oid, Oid)>,
}

impl Details {
    /// 替换文件列表并推进缓存版本号。
    pub(super) fn set_files(&mut self, files: Vec<Change>) {
        self.files = files;
        self.files_version = self.files_version.wrapping_add(1);
        *self.file_tree_cache.borrow_mut() = None;
    }

    /// 清空文件列表并推进缓存版本号。
    pub(super) fn clear_files(&mut self) {
        if !self.files.is_empty() {
            self.files.clear();
            self.files_version = self.files_version.wrapping_add(1);
            *self.file_tree_cache.borrow_mut() = None;
        }
    }

    /// 获取或缓存当前提交的折叠目录树列表。
    pub(in crate::preview::git) fn cached_file_tree(
        &self,
        folded_dirs: &BTreeSet<String>,
    ) -> Rc<Vec<view::FileEntry>> {
        if let Some((ver, folded, entries)) = self.file_tree_cache.borrow().as_ref()
            && *ver == self.files_version
            && folded == folded_dirs
        {
            return Rc::clone(entries);
        }
        let entries = Rc::new(view::build_file_tree(&self.files, folded_dirs));
        *self.file_tree_cache.borrow_mut() =
            Some((self.files_version, folded_dirs.clone(), Rc::clone(&entries)));
        entries
    }
}

/// Git 主区域展示模式：提交历史、未提交变更、仓库全部文件。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum GitMode {
    #[default]
    History,
    Changes,
    Files,
}

/// 页签定位只保留已核对的对象身份，不保存工作文件、审批或索引内容。
#[derive(Clone)]
pub(super) struct Location {
    mode: GitMode,
    commit: Option<Oid>,
    parent: usize,
    file: Option<Change>,
}

/// 后台页签保留的轻量已加载快照，切回时可零延迟显示并异步复核实况。
pub(super) struct CachedRepo {
    snapshot: Arc<History>,
    status: gitspace_domain::history::Status,
    graph: Vec<GraphLane>,
    graph_state: GraphState,
    tree: Vec<TreeRow>,
    action_records: Vec<gitspace_workspace::ActionRecord>,
    authors: Arc<Vec<(String, usize)>>,
    max_lane: usize,
    badges: BTreeMap<Oid, Vec<RefBadge>>,
    detail: Details,
    mode: GitMode,
    repo_files_all: Arc<Vec<PathBuf>>,
    repo_files_loaded_oid: Option<Oid>,
    repo_files_loaded: bool,
    repo_files_preview: Option<gitspace_workspace::RepoFilePreview>,
    repo_files_preview_lines: Arc<Vec<String>>,
    quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
}

/// 仅在同一工作区的 Git 页面存活。重回页签时立即恢复完整工作与审阅上下文并异步静默核验。
pub(super) struct SavedTab {
    query: Query,
    location: Location,
    search: Entity<InputState>,
    nav: Navigator,
    layout: Layout,
    author: Option<String>,
    compare_base: Option<Oid>,
    focused_ref_key: Option<String>,
    scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    patch_scroll: UniformListScrollHandle,
    changes_filter: Entity<InputState>,
    changes_folded_dirs: BTreeSet<String>,
    review_options: ReviewOptions,
    staged_folded: bool,
    unstaged_folded: bool,
    generated_folded: bool,
    changes_scroll: UniformListScrollHandle,
    repo_files_search: Entity<InputState>,
    repo_files_folded: BTreeSet<String>,
    repo_files_selected: Option<PathBuf>,
    repo_files_list_scroll: UniformListScrollHandle,
    repo_files_preview_scroll: UniformListScrollHandle,
    file_history: Option<FileHistoryState>,
    diff_find_open: bool,
    diff_find_input: Entity<InputState>,
    annotations: AnnotationPaneState,
    checkpoints_open: bool,
    checkpoints_entries: Vec<gitspace_domain::checkpoints::CheckpointEntry>,
    checkpoints_active_diff: Option<checkpoints::ActiveCheckpointDiff>,
    checkpoints_compare_from: Option<gitspace_application::review::Uuid>,
    selected_req_id: Option<String>,
    term_expanded: bool,
    term_history: Vec<String>,
    cached: Option<CachedRepo>,
}

/// Git 页签条的布局单元：独立检出页签或同需求自动归组的页签组。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TabStripItem {
    /// 未成组的独立页签，携带其在 `GitPage::tabs` 中的下标。
    Standalone(usize),
    /// 同一需求关联的两个及以上工作树页签组。
    Group {
        /// 需求编号（如 `REQ-20261222-006`）。
        req_id: String,
        /// 需求简称或标题。
        title: String,
        /// 组内页签在 `GitPage::tabs` 中的下标（保持打开顺序）。
        members: Vec<usize>,
    },
}

/// 将新页签插入列表：若与既有页签同属一个需求，则紧跟在该组最后一个成员后。
pub(super) fn insert_tab_grouped<F>(
    tabs: &mut Vec<CheckoutIdentity>,
    new_co: CheckoutIdentity,
    req_of: F,
) where
    F: Fn(&CheckoutIdentity) -> Option<String>,
{
    if tabs.contains(&new_co) {
        return;
    }
    if let Some(req_id) = req_of(&new_co)
        && let Some(pos) = tabs
            .iter()
            .rposition(|co| req_of(co).as_deref() == Some(req_id.as_str()))
    {
        tabs.insert(pos + 1, new_co);
        return;
    }
    tabs.push(new_co);
}

/// 按需求编号聚合页签列表：同一需求出现 2 次及以上时归为页签组，否则保持独立页签。
pub(super) fn plan_tab_strip<F>(tabs: &[CheckoutIdentity], req_of: F) -> Vec<TabStripItem>
where
    F: Fn(&CheckoutIdentity) -> Option<(String, String)>,
{
    let meta: Vec<Option<(String, String)>> = tabs.iter().map(req_of).collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (id, _) in meta.iter().flatten() {
        *counts.entry(id.clone()).or_insert(0) += 1;
    }
    let mut emitted: BTreeSet<String> = BTreeSet::new();
    let mut items = Vec::with_capacity(tabs.len());
    for (idx, info) in meta.iter().enumerate() {
        if let Some((req_id, title)) = info
            && counts.get(req_id).copied().unwrap_or(0) >= 2
        {
            if emitted.insert(req_id.clone()) {
                let members: Vec<usize> = meta
                    .iter()
                    .enumerate()
                    .filter_map(|(j, m)| {
                        m.as_ref().is_some_and(|(id, _)| id == req_id).then_some(j)
                    })
                    .collect();
                let best_title = if !title.is_empty() {
                    title.clone()
                } else {
                    members
                        .iter()
                        .filter_map(|&j| meta[j].as_ref().map(|(_, t)| t.as_str()))
                        .find(|t| !t.is_empty())
                        .unwrap_or_default()
                        .to_owned()
                };
                items.push(TabStripItem::Group {
                    req_id: req_id.clone(),
                    title: best_title,
                    members,
                });
            }
            continue;
        }
        items.push(TabStripItem::Standalone(idx));
    }
    items
}

/// 根据需求编号稳定映射到 6 色页签组色盘下标。
pub(super) fn req_group_color_index(req_id: &str) -> usize {
    let mut hash: u32 = 2_166_136_261;
    for b in req_id.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16_777_619);
    }
    (hash as usize) % 6
}

/// 生成紧凑的页签组标题（如 `#006 均质炉补选`），无标题时回退完整需求编号。
pub(super) fn short_req_group_label(req_id: &str, title: &str) -> String {
    let short_id = req_id
        .rsplit('-')
        .next()
        .filter(|s| !s.is_empty() && s.len() <= 6 && s != &req_id)
        .map(|s| format!("#{s}"))
        .unwrap_or_else(|| req_id.to_owned());
    let t = title.trim();
    if t.is_empty() {
        req_id.to_owned()
    } else {
        format!("{short_id} {t}")
    }
}

/// 基于需求看板与检出路径/分支解析工作树所属需求编号与标题（主检出与模板工作树返回 `None`）。
pub(super) fn resolve_req_for_checkout(
    board: Option<&work::Board>,
    co: &CheckoutIdentity,
    head: Option<&gitspace_domain::Head>,
) -> Option<(String, String)> {
    if co.git_dir == co.repo.common.path || commands::is_template_worktree_path(&co.relative_path) {
        return None;
    }
    let branch = match head {
        Some(gitspace_domain::Head::Branch(b)) => b.as_str(),
        _ => "",
    };
    let path_str = co.relative_path.display().to_string();
    let mut found: Option<(String, String)> = None;
    if let Some(b) = board {
        for page in b.pages() {
            let id = &page.document.key.id;
            if (!branch.is_empty() && branch.contains(id)) || path_str.contains(id) {
                found = Some((id.clone(), page.document.title.clone()));
                break;
            }
        }
    }
    if found.is_none() {
        found = work::extract_req_from_worktree(branch, &co.relative_path);
    }
    if let Some((ref id, ref mut title)) = found
        && let Some(b) = board
        && let Some(page) = b.pages().find(|pg| &pg.document.key.id == id)
        && !page.document.title.trim().is_empty()
    {
        *title = page.document.title.clone();
    }
    found
}

/// 按检出 `git_dir` 跟踪的工作区级 AI 提交说明异步任务状态。
#[derive(Clone)]
pub(super) enum AiCommitJobState {
    /// 正在后台异步调用第三方 AI Agent 生成提交说明（支持实时流式预览与主动停止）。
    Running {
        /// 本次任务的唯一编号。
        job_id: u64,
        /// 便于状态胶囊与通知展示的仓库短名。
        repo_label: String,
        /// 协作式取消令牌。
        cancel: gitspace_workspace::CancelToken,
        /// 增量接收的流式输出预览缓冲。
        stream_preview: Arc<std::sync::Mutex<String>>,
    },
    /// 用户切离原仓库期间已生成完成，切回该仓库时自动回填至提交框。
    Ready {
        /// 生成该提交说明的 Agent 名称。
        agent_name: String,
        /// 生成的多行提交说明正文。
        message: String,
    },
    /// 用户切离原仓库期间请求失败，切回时提示错误信息并清除。
    Failed(String),
}

/// 决策 4A：按检出 `git_dir` 跟踪的提交前 Diff 风险自检任务状态。
#[derive(Clone)]
pub(super) enum RiskCheckJobState {
    /// 正在后台分析已脱敏暂存 Diff。
    Running {
        /// 本次自检任务编号。
        job_id: u64,
        /// 协作式取消令牌。
        cancel: gitspace_workspace::CancelToken,
    },
    /// 已生成结构化风险报告，可供用户打开弹窗查看并转为行级批注。
    Ready(gitspace_workspace::DiffRiskReport),
    /// 自检失败原因。
    Failed(String),
}

/// 根据正在后台运行中的 AI 提交说明任务生成顶部状态胶囊文案。
pub(super) fn format_running_ai_commit_label(
    jobs: &BTreeMap<PathBuf, AiCommitJobState>,
) -> Option<String> {
    let mut running = jobs.values().filter_map(|st| match st {
        AiCommitJobState::Running { repo_label, .. } => Some(repo_label.as_str()),
        AiCommitJobState::Ready { .. } | AiCommitJobState::Failed(_) => None,
    });
    let first = running.next()?;
    let rest = running.count();
    if rest == 0 {
        Some(format!("AI 生成提交说明 · {first}"))
    } else {
        Some(format!("AI 生成提交说明 ({} 个仓库)", rest + 1))
    }
}

mod actions_ui;
mod handlers;
mod lifecycle;
mod show_git;
mod state;
#[cfg(test)]
mod tests;
use actions_ui::{
    ConflictBatchMode, has_conflict_markers, next_conflict_line, resolve_conflict_markers,
    resolve_primary_repo_rel,
};
pub(in crate::preview) use state::{
    ActionModalState, AnnotationPaneState, ChangesPaneState, DiffFindState, GitPage,
    RepoFilesState, Response, checkout_matches_hint,
};
use state::{
    GitPageInit, LocateHint, ReviewOptions, TermDrawerState, assemble_loaded_response,
    filtered_index_paths, next_review_row,
};
