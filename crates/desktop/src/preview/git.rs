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

const MAX_CACHED_REPO_TABS: usize = 6;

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
struct ChangesCacheKey {
    category: gitspace_domain::history::ReviewFilter,
    files_version: u64,
    filter: String,
    tree_mode: bool,
    staged_folded: bool,
    unstaged_folded: bool,
    generated_folded: bool,
    folded_version: u64,
}

struct ChangesRowsCache {
    key: ChangesCacheKey,
    model: Arc<ChangesDisplayModel>,
}

/// 单次 O(N) 构建目录树与各目录批量操作路径（避免渲染期 O(D·N) 前缀扫描）。
fn build_changes_tree_rows(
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
struct RepoFilesCacheKey {
    filtered_version: u64,
    folded_version: u64,
    file_tree_mode: bool,
    searching: bool,
}

struct RepoFilesEntriesCache {
    key: RepoFilesCacheKey,
    entries: Arc<Vec<FileEntry>>,
}

/// 单文件完整提交历史视图状态（基于 `git log --follow`）。
#[derive(Clone, Debug)]
struct FileHistoryState {
    path: PathBuf,
    commits: Vec<Commit>,
    selected: Option<usize>,
    loading: bool,
}

/// 预计算的作者统计表，避免在渲染线程每次打开下拉菜单都全量扫描提交列表。
fn compute_authors(commits: &[gitspace_domain::history::Commit]) -> Arc<Vec<(String, usize)>> {
    let mut names = BTreeMap::<String, usize>::new();
    for c in commits {
        *names.entry(c.author.clone()).or_insert(0) += 1;
    }
    Arc::new(names.into_iter().collect())
}

/// 按提交或引用构造轻量页签去重键。
fn anchors_key(anchors: &[Anchor]) -> String {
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
    fn filter_identity(&self) -> (bool, BTreeSet<&str>) {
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
    fn dedup_anchor_key(&self) -> String {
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
    fn resolve(&mut self, reader: &LocalWorkspace) -> io::Result<()> {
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
    fn tips(&self) -> Vec<Oid> {
        self.anchors
            .iter()
            .map(|a| a.oid.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// 刷新时核实每条引用名及其对象，拒绝悄悄替换为同名新目标。
    fn validate(&self, h: &History) -> io::Result<()> {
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
type FileTreeCache = RefCell<Option<(u64, BTreeSet<String>, Rc<Vec<FileEntry>>)>>;

#[derive(Default)]
pub(super) struct Details {
    commit: Option<usize>,
    parent: usize,
    files: Vec<Change>,
    files_version: u64,
    /// 提交变更目录树缓存（键：`(files_version, folded_dirs)`），避免每帧重建树。
    file_tree_cache: FileTreeCache,
    row: Option<usize>,
    patch: Patch,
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
struct CachedRepo {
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
struct SavedTab {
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
fn resolve_req_for_checkout(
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
fn format_running_ai_commit_label(jobs: &BTreeMap<PathBuf, AiCommitJobState>) -> Option<String> {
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

/// 「工作区变更」模式的筛选、折叠、多选与虚拟化列表缓存状态。
#[derive(Clone, Copy, Default)]
struct ReviewOptions {
    category: gitspace_domain::history::ReviewFilter,
    composer_collapsed: bool,
}

/// 当前检出独立的变更列表与审阅选项。
pub(super) struct ChangesPaneState {
    options: ReviewOptions,
    pub(super) filter: Entity<InputState>,
    _filter_sub: Subscription,
    pub(super) folded_dirs: BTreeSet<String>,
    pub(super) folded_version: u64,
    pub(super) selected: BTreeSet<usize>,
    pub(super) anchor: Option<usize>,
    pub(super) staged_folded: bool,
    pub(super) unstaged_folded: bool,
    pub(super) generated_folded: bool,
    pub(super) scroll: UniformListScrollHandle,
    rows_cache: RefCell<Option<ChangesRowsCache>>,
}

/// 批量操作只接收匹配当前筛选的路径，已暂存与工作区两侧严格隔离。
fn filtered_index_paths(
    files: &[Change],
    visible: &[usize],
    stage: bool,
    generated: &[String],
) -> Vec<PathBuf> {
    visible
        .iter()
        .filter_map(|&i| files.get(i))
        .filter(|c| {
            if stage {
                matches!(c.side, Side::Working | Side::New)
                    && !gitspace_domain::policy::matches_generated_file(
                        &c.path.to_string_lossy(),
                        generated,
                    )
            } else {
                c.side == Side::Index
            }
        })
        .map(|c| c.path.clone())
        .collect()
}

/// 快捷暂存后优先选同侧下一项，列表尾部退回上一项。候选只能来自筛选结果。
fn next_review_row(
    files: &[Change],
    visible: &[usize],
    base: usize,
    staged: Option<bool>,
    previous: Option<&Change>,
) -> Option<usize> {
    let mut last = None;
    let mut same_path = None;
    let mut first = None;
    for &i in visible {
        let Some(c) = files.get(i) else { continue };
        first.get_or_insert(i);
        if previous.is_some_and(|prev| prev.path == c.path) {
            same_path = Some(i);
        }
        if staged == Some(c.side == Side::Index) {
            if i >= base {
                return Some(i);
            }
            last = Some(i);
        }
    }
    last.or(same_path).or(first)
}

impl ChangesPaneState {
    /// 构建工作区变更子状态并持有过滤输入订阅。
    fn new(filter: Entity<InputState>, sub: Subscription) -> Self {
        Self {
            filter,
            _filter_sub: sub,
            options: ReviewOptions::default(),
            folded_dirs: BTreeSet::new(),
            folded_version: 0,
            selected: BTreeSet::new(),
            anchor: None,
            staged_folded: false,
            unstaged_folded: false,
            generated_folded: true,
            scroll: UniformListScrollHandle::new(),
            rows_cache: RefCell::new(None),
        }
    }

    /// 推进显示模型缓存版本（如 `git.generated_files` 规则变更后强制重分组）。
    pub(super) fn bump_cache(&mut self) {
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 切换单个目录的折叠状态并推进缓存版本。
    pub(super) fn toggle_dir(&mut self, store_key: String) {
        if !self.folded_dirs.remove(&store_key) {
            self.folded_dirs.insert(store_key);
        }
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 批量替换折叠目录集合并推进缓存版本。
    pub(super) fn set_folded_dirs(&mut self, dirs: BTreeSet<String>) {
        self.folded_dirs = dirs;
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 返回已缓存或按需重建的虚拟化变更显示模型（单次 O(N) 树聚合，将生成文件折入独立组）。
    pub(super) fn display_model(
        &self,
        files: &[Change],
        files_version: u64,
        tree_mode: bool,
        generated_patterns: &[String],
        cx: &App,
    ) -> Arc<ChangesDisplayModel> {
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let key = ChangesCacheKey {
            category: self.options.category,
            files_version,
            filter: filter.clone(),
            tree_mode,
            staged_folded: self.staged_folded,
            unstaged_folded: self.unstaged_folded,
            generated_folded: self.generated_folded,
            folded_version: self.folded_version,
        };
        if let Some(hit) = self
            .rows_cache
            .borrow()
            .as_ref()
            .filter(|c| c.key == key)
            .map(|c| c.model.clone())
        {
            return hit;
        }
        let mut staged = Vec::new();
        let mut unstaged = Vec::new();
        let mut generated = Vec::new();
        let mut generated_paths = Vec::new();
        let mut all_staged_count = 0usize;
        for (idx, c) in files.iter().enumerate() {
            let rel_str = c.path.display().to_string().replace('\\', "/");
            let is_gen = c.side == Side::Working
                && !generated_patterns.is_empty()
                && gitspace_domain::policy::matches_generated_file(&rel_str, generated_patterns);
            if c.side == Side::Index {
                all_staged_count += 1;
            } else if is_gen {
                generated_paths.push(rel_str);
            }
            if c.side != Side::Conflict && !self.options.category.includes(&c.path) {
                continue;
            }
            if !filter.is_empty()
                && !c
                    .path
                    .display()
                    .to_string()
                    .to_lowercase()
                    .contains(&filter)
            {
                continue;
            }
            if c.side == Side::Index {
                staged.push((idx, c));
            } else if is_gen {
                generated.push((idx, c));
            } else {
                unstaged.push((idx, c));
            }
        }
        let all_generated_count = generated_paths.len();
        let all_unstaged_count = files
            .len()
            .saturating_sub(all_staged_count)
            .saturating_sub(all_generated_count);
        let visible_order = Arc::new(
            staged
                .iter()
                .chain(unstaged.iter())
                .chain(generated.iter())
                .map(|(idx, _)| *idx)
                .collect::<Vec<_>>(),
        );
        let mut rows = Vec::new();
        let mut all_dir_keys = Vec::new();
        if !files.is_empty() {
            rows.push(ChangesRow::SectionHeader {
                staged: true,
                count: staged.len(),
                all_count: all_staged_count,
                folded: self.staged_folded,
            });
            if !self.staged_folded {
                if staged.is_empty() {
                    rows.push(ChangesRow::EmptyHint("暂无已暂存文件"));
                } else if tree_mode && filter.is_empty() {
                    build_changes_tree_rows(
                        "s/",
                        &staged,
                        &self.folded_dirs,
                        &mut all_dir_keys,
                        &mut rows,
                    );
                } else {
                    for &(orig_idx, _) in &staged {
                        rows.push(ChangesRow::File { orig_idx, depth: 0 });
                    }
                }
            }
            rows.push(ChangesRow::SectionHeader {
                staged: false,
                count: unstaged.len(),
                all_count: all_unstaged_count,
                folded: self.unstaged_folded,
            });
            if !self.unstaged_folded {
                if unstaged.is_empty() {
                    rows.push(ChangesRow::EmptyHint("暂无未暂存变更"));
                } else if tree_mode && filter.is_empty() {
                    build_changes_tree_rows(
                        "u/",
                        &unstaged,
                        &self.folded_dirs,
                        &mut all_dir_keys,
                        &mut rows,
                    );
                } else {
                    for &(orig_idx, _) in &unstaged {
                        rows.push(ChangesRow::File { orig_idx, depth: 0 });
                    }
                }
            }
            if all_generated_count > 0 {
                rows.push(ChangesRow::GeneratedHeader {
                    count: generated.len(),
                    all_count: all_generated_count,
                    folded: self.generated_folded,
                });
                if !self.generated_folded {
                    if generated.is_empty() {
                        rows.push(ChangesRow::EmptyHint("筛选后无匹配生成文件"));
                    } else if tree_mode && filter.is_empty() {
                        build_changes_tree_rows(
                            "g/",
                            &generated,
                            &self.folded_dirs,
                            &mut all_dir_keys,
                            &mut rows,
                        );
                    } else {
                        for &(orig_idx, _) in &generated {
                            rows.push(ChangesRow::File { orig_idx, depth: 0 });
                        }
                    }
                }
            }
        }
        let model = Arc::new(ChangesDisplayModel {
            rows,
            visible_order,
            all_dir_keys: Arc::new(all_dir_keys),
            all_staged_count,
            all_generated_count,
            generated_paths: Arc::new(generated_paths),
        });
        *self.rows_cache.borrow_mut() = Some(ChangesRowsCache {
            key,
            model: model.clone(),
        });
        model
    }

    /// 清空变更列表的多选集合与 Shift 连选锚点。
    pub(super) fn reset_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }
}

/// 「仓库文件」浏览与预览模式的完整子状态。
pub(super) struct RepoFilesState {
    pub(super) all: Arc<Vec<PathBuf>>,
    pub(super) filtered: Vec<PathBuf>,
    pub(super) filtered_version: u64,
    pub(super) search: Entity<InputState>,
    _search_sub: Subscription,
    pub(super) folded: BTreeSet<String>,
    pub(super) folded_version: u64,
    entries_cache: RefCell<Option<RepoFilesEntriesCache>>,
    pub(super) list_scroll: UniformListScrollHandle,
    pub(super) selected: Option<PathBuf>,
    pub(super) preview: Option<gitspace_workspace::RepoFilePreview>,
    pub(super) preview_lines: Arc<Vec<String>>,
    pub(super) preview_syntax: Option<(syntax::Lang, u8, Arc<Vec<syntax::LineTokens>>)>,
    pub(super) preview_scroll: UniformListScrollHandle,
    pub(in crate::preview::git) selection: diff_selection::PlainSelectionState,
    pub(super) loaded_oid: Option<Oid>,
    pub(super) loaded: bool,
    pub(super) origins: Arc<Vec<LineOrigin>>,
    pub(super) annotate: bool,
}

impl RepoFilesState {
    /// 构建仓库文件浏览子状态并持有检索框订阅。
    fn new(search: Entity<InputState>, sub: Subscription) -> Self {
        Self {
            all: Arc::new(vec![]),
            filtered: vec![],
            filtered_version: 0,
            search,
            _search_sub: sub,
            folded: BTreeSet::new(),
            folded_version: 0,
            entries_cache: RefCell::new(None),
            list_scroll: UniformListScrollHandle::new(),
            selected: None,
            preview: None,
            preview_lines: Arc::new(vec![]),
            preview_syntax: None,
            preview_scroll: UniformListScrollHandle::new(),
            selection: diff_selection::PlainSelectionState::default(),
            loaded_oid: None,
            loaded: false,
            origins: Arc::new(vec![]),
            annotate: false,
        }
    }

    /// 根据检索词过滤仓库全部文件列表并推进缓存版本。
    pub(super) fn filter(&mut self, cx: &App) {
        let q = self.search.read(cx).value().trim().to_lowercase();
        if q.is_empty() {
            self.filtered = (*self.all).clone();
        } else {
            self.filtered = self
                .all
                .iter()
                .filter(|p| p.display().to_string().to_lowercase().contains(&q))
                .cloned()
                .collect();
        }
        self.filtered_version = self.filtered_version.wrapping_add(1);
    }

    /// 切换单个目录的折叠状态并推进缓存版本。
    pub(super) fn toggle_dir(&mut self, key: String) {
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 移除目录折叠键并推进缓存版本。
    pub(super) fn unfold_dir(&mut self, key: &str) {
        if self.folded.remove(key) {
            self.folded_version = self.folded_version.wrapping_add(1);
        }
    }

    /// 写入预览结果并一次性切分缓存文本行，避免每帧重复切行分配。
    pub(super) fn set_preview(&mut self, preview: Option<gitspace_workspace::RepoFilePreview>) {
        self.preview_lines = Arc::new(
            preview
                .as_ref()
                .and_then(|p| p.text.as_deref())
                .map(|t| t.lines().map(str::to_owned).collect())
                .unwrap_or_default(),
        );
        self.preview_syntax = None;
        self.preview = preview;
    }

    /// 返回已缓存的目录树/平铺行清单（零 `Vec<Change>` 临时分配）。
    pub(in crate::preview::git) fn entries(
        &self,
        file_tree_mode: bool,
        cx: &App,
    ) -> Arc<Vec<FileEntry>> {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.entries_with_search(file_tree_mode, searching)
    }

    /// 按显式检索标志返回缓存行清单（供 `scroll_to_file` 复用）。
    fn entries_with_search(&self, file_tree_mode: bool, searching: bool) -> Arc<Vec<FileEntry>> {
        let key = RepoFilesCacheKey {
            filtered_version: self.filtered_version,
            folded_version: self.folded_version,
            file_tree_mode,
            searching,
        };
        if let Some(hit) = self
            .entries_cache
            .borrow()
            .as_ref()
            .filter(|c| c.key == key)
            .map(|c| c.entries.clone())
        {
            return hit;
        }
        let built = if file_tree_mode && !searching {
            build_path_tree(&self.filtered, &self.folded)
        } else {
            (0..self.filtered.len())
                .map(|index| FileEntry::File { index, depth: 0 })
                .collect()
        };
        let entries = Arc::new(built);
        *self.entries_cache.borrow_mut() = Some(RepoFilesEntriesCache {
            key,
            entries: entries.clone(),
        });
        entries
    }

    /// 计算「仓库文件」树或平铺列表中的目标行下标并滚动到可见区域。
    pub(super) fn scroll_to_file(&self, target: &Path, file_tree_mode: bool) {
        let Some(idx) = self.filtered.iter().position(|p| p == target) else {
            return;
        };
        let row = if file_tree_mode {
            let entries = self.entries_with_search(true, false);
            entries
                .iter()
                .position(|e| matches!(e, FileEntry::File { index, .. } if *index == idx))
                .unwrap_or(idx)
        } else {
            idx
        };
        self.list_scroll.scroll_to_item(row, ScrollStrategy::Center);
    }
}

/// 差异视图页内搜索条状态。
pub(super) struct DiffFindState {
    pub(super) open: bool,
    pub(super) input: Entity<InputState>,
    _sub: Subscription,
    pub(super) matches: Vec<(usize, std::ops::Range<usize>)>,
    pub(super) cursor: usize,
}

impl DiffFindState {
    /// 构建差异页内搜索状态并持有输入订阅。
    fn new(input: Entity<InputState>, sub: Subscription) -> Self {
        Self {
            open: false,
            input,
            _sub: sub,
            matches: vec![],
            cursor: 0,
        }
    }

    /// 按当前差异搜索框重新扫描命中区间（大小写不敏感，上限 10,000 条）。
    pub(super) fn recompute(&mut self, patch: &Patch, cx: &App) {
        let query = self.input.read(cx).value().to_string();
        let needle = query.trim();
        if !self.open || needle.is_empty() {
            self.matches.clear();
            self.cursor = 0;
            return;
        }
        self.matches = patch.find_matches(needle);
        if self.cursor >= self.matches.len() {
            self.cursor = 0;
        }
    }

    /// 关闭页内搜索条并清空命中结果。
    pub(super) fn close(&mut self) {
        self.open = false;
        self.matches.clear();
        self.cursor = 0;
    }
}

/// 行级审阅批注侧栏状态。
pub(super) struct AnnotationPaneState {
    pub(super) items: Vec<gitspace_workspace::GitLineAnnotation>,
    /// 最近成功读取或保存的版本，避免另一窗口更新后被当前缓存覆盖。
    saved: Vec<gitspace_workspace::GitLineAnnotation>,
    pub(super) open: bool,
    pub(super) scope_all: bool,
    /// 原始路径、批注正文、选段共用同一查询，状态在当前检出内隔离。
    filter: Entity<InputState>,
    _filter_subscription: Subscription,
    status: usize,
    browse_paths: bool,
    preview_jump: Option<(PathBuf, usize)>,
    /// 待跨文件/展开折叠完成的定位目标 `(file_path, left, line_no)`。
    pub(super) pending_jump: Option<(String, bool, usize)>,
    /// 若当前检出为受管需求任务树，记录对应需求编号以启用 `review-notes.md` 同步提示。
    pub(super) managed_req_id: Option<String>,
    /// 当前受管需求任务树官方 `review-notes.md` 批注只读镜像。
    pub(super) req_review_notes: Vec<gitspace_application::review::Note>,
}

impl AnnotationPaneState {
    /// 构建批注侧栏状态。
    fn new(
        items: Vec<gitspace_workspace::GitLineAnnotation>,
        open: bool,
        scope_all: bool,
        w: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(w, cx).placeholder("过滤文件路径、批注或选段…"));
        let sub = cx.subscribe(&filter, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            filter,
            _filter_subscription: sub,
            status: 0,
            browse_paths: false,
            preview_jump: None,
            saved: items.clone(),
            items,
            open,
            scope_all,
            pending_jump: None,
            managed_req_id: None,
            req_review_notes: Vec::new(),
        }
    }
}

/// Git 写操作参数输入抽屉与多行提交说明状态。
pub(super) struct ActionModalState {
    pub(super) open: bool,
    pub(super) target: Option<Oid>,
    /// 保留提交/修补时的完整多行说明（单行 `InputState` 会剥离换行符）。
    pub(super) multiline: Option<String>,
    pub(super) kind: GitAction,
    pub(super) parameter: Entity<InputState>,
    /// 推送附加选项（`-u` / `--force-with-lease`）。
    pub(super) push_options: gitspace_domain::history::PushOptions,
    /// 储藏附加选项（`-m` / `-u` / `--keep-index`）。
    pub(super) stash_options: gitspace_domain::history::StashOptions,
    /// 可视化交互式变基绑定的逐笔自定义提交说明覆盖表。
    pub(super) rebase_messages: BTreeMap<Oid, String>,
}

impl ActionModalState {
    /// 构建默认关闭的写操作参数抽屉状态。
    fn new(kind: GitAction, parameter: Entity<InputState>) -> Self {
        Self {
            open: false,
            target: None,
            multiline: None,
            kind,
            parameter,
            push_options: gitspace_domain::history::PushOptions::default(),
            stash_options: gitspace_domain::history::StashOptions::default(),
            rebase_messages: BTreeMap::new(),
        }
    }

    /// 关闭参数抽屉并清空目标提交及附加选项。
    pub(super) fn close(&mut self) {
        self.open = false;
        self.target = None;
        self.push_options = gitspace_domain::history::PushOptions::default();
        self.stash_options = gitspace_domain::history::StashOptions::default();
        self.rebase_messages.clear();
    }
}

/// Git 页面底部内嵌命令与终端抽屉状态。
pub(in crate::preview) struct TermDrawerState {
    pub(in crate::preview) open: bool,
    pub(in crate::preview) expanded: bool,
    pub(in crate::preview) active_bg_run: Option<u64>,
    pub(in crate::preview) history: Vec<String>,
}

/// 统一构造 `GitPage` 所需的装配参数，消除多处重复结构体字面量初始化。
struct GitPageInit {
    query: Query,
    tabs: Vec<CheckoutIdentity>,
    inactive: Vec<SavedTab>,
    collapsed_tab_groups: BTreeSet<String>,
    snapshot: Arc<History>,
    status: gitspace_domain::history::Status,
    tree: Vec<TreeRow>,
    action_records: Vec<gitspace_workspace::ActionRecord>,
    nav: Navigator,
    layout: Layout,
    badges: BTreeMap<Oid, Vec<RefBadge>>,
    authors: Arc<Vec<(String, usize)>>,
    max_lane: usize,
    author: Option<String>,
    compare_base: Option<Oid>,
    file_tree_mode: bool,
    graph: Vec<GraphLane>,
    graph_state: GraphState,
    mode: GitMode,
    search: Entity<InputState>,
    detail: Details,
    scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    patch_scroll: UniformListScrollHandle,
    focused_ref_key: Option<String>,
    commit_msg: Entity<TextareaState>,
    commit_amend: bool,
    changes_filter: Entity<InputState>,
    changes_folded_dirs: BTreeSet<String>,
    review_options: ReviewOptions,
    staged_folded: bool,
    unstaged_folded: bool,
    generated_folded: bool,
    changes_scroll: UniformListScrollHandle,
    repo_files_search: Option<Entity<InputState>>,
    repo_files_folded: BTreeSet<String>,
    repo_files_selected: Option<PathBuf>,
    repo_files_list_scroll: UniformListScrollHandle,
    repo_files_preview_scroll: UniformListScrollHandle,
    repo_files_all: Arc<Vec<PathBuf>>,
    repo_files_loaded_oid: Option<Oid>,
    repo_files_loaded: bool,
    repo_files_preview: Option<gitspace_workspace::RepoFilePreview>,
    repo_files_preview_lines: Arc<Vec<String>>,
    file_history: Option<FileHistoryState>,
    diff_find_input: Option<Entity<InputState>>,
    diff_find_open: bool,
    term: TermDrawerState,
    selected_req_id: Option<String>,
    annotations: AnnotationPaneState,
    checkpoints_open: bool,
    checkpoints_entries: Vec<gitspace_domain::checkpoints::CheckpointEntry>,
    checkpoints_active_diff: Option<checkpoints::ActiveCheckpointDiff>,
    checkpoints_compare_from: Option<gitspace_application::review::Uuid>,
    quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
}

/// 前台视图。筛选不修改图的拓扑关系。
pub(super) struct GitPage {
    pub(super) query: Query,
    tabs: Vec<CheckoutIdentity>,
    inactive: Vec<SavedTab>,
    /// 当前被折叠的同需求页签组集合（以需求编号为键）。
    pub(super) collapsed_tab_groups: BTreeSet<String>,
    pub(super) snapshot: Arc<History>,
    /// 与不可变历史快照解耦的可变工作区/暂存区状态，避免 `StatusRefreshed` 触发 `Arc::make_mut` 深拷贝万条提交。
    pub(super) status: gitspace_domain::history::Status,
    tree: Vec<TreeRow>,
    pub(super) tree_version: u64,
    action_records: Vec<gitspace_workspace::ActionRecord>,
    nav: Navigator,
    pub(super) layout: Layout,
    badges: BTreeMap<Oid, Vec<RefBadge>>,
    authors: Arc<Vec<(String, usize)>>,
    max_lane: usize,
    found: Option<BTreeSet<Oid>>,
    author: Option<String>,
    compare_base: Option<Oid>,
    pub(super) file_tree_mode: bool,
    folded_dirs: BTreeSet<String>,
    page_error: Option<String>,
    /// 详情顶部提交消息区是否展开显示全部正文。
    pub(super) commit_msg_expanded: bool,
    /// 当前在左侧引用/工作树栏中定位高亮的行键。
    pub(super) focused_ref_key: Option<String>,
    graph: Vec<GraphLane>,
    graph_state: GraphState,
    filtered_graph: Arc<Vec<FilteredLane>>,
    full_search: Option<FullSearchState>,
    mode: GitMode,
    search: Entity<InputState>,
    _events: Subscription,
    visible: Vec<usize>,
    detail: Details,
    scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    patch_scroll: UniformListScrollHandle,
    commit_msg: Entity<TextareaState>,
    commit_amend: bool,
    file_history: Option<FileHistoryState>,
    quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
    selected_req_id: Option<String>,
    /// 写操作参数抽屉子状态。
    pub(super) action_modal: ActionModalState,
    /// 「工作区变更」筛选、折叠与多选子状态。
    pub(super) changes: ChangesPaneState,
    /// 「仓库文件」浏览与预览子状态。
    pub(super) repo_files: RepoFilesState,
    /// 差异页内搜索子状态。
    pub(super) diff_find: DiffFindState,
    /// 底部内嵌命令与终端抽屉子状态。
    pub(in crate::preview) term: TermDrawerState,
    /// 行级审阅批注侧栏子状态。
    pub(super) annotations: AnnotationPaneState,
    /// AI 编码检查点面板与对比上下文。
    checkpoints: checkpoints::CheckpointDrawerState,
    /// 当前仓库生效的 `git.generated_files` 规则（用于变更分组折叠、警示降噪与防误暂存）。
    pub(super) generated_files: Vec<String>,
}

impl GitPage {
    /// 清空全部后台非激活 Git 页签缓存快照（闲置标签回收时调用）。
    pub(super) fn trim_inactive_tabs(&mut self) {
        for slot in &mut self.inactive {
            slot.cached = None;
        }
    }

    /// 判断当前是否处于「工作区变更」模式。
    pub(super) fn is_changes_mode(&self) -> bool {
        self.mode == GitMode::Changes
    }

    /// 返回当前详情区正在展示的提交（优先快照提交，其次全仓检索或文件历史选中提交）。
    pub(super) fn active_commit(&self) -> Option<&Commit> {
        self.detail
            .commit
            .and_then(|i| self.snapshot.commits.get(i))
            .or_else(|| {
                self.full_search
                    .as_ref()
                    .and_then(|fs| fs.selected.and_then(|i| fs.commits.get(i)))
            })
            .or_else(|| {
                self.file_history
                    .as_ref()
                    .and_then(|fh| fh.selected.and_then(|i| fh.commits.get(i)))
            })
    }

    /// 只按对象定位，不在重新加载后使用旧下标。
    fn location(&self) -> Location {
        Location {
            mode: self.mode,
            commit: self
                .detail
                .commit
                .and_then(|i| self.snapshot.commits.get(i))
                .map(|c| c.oid.clone()),
            parent: self.detail.parent,
            file: self
                .detail
                .row
                .and_then(|i| self.detail.files.get(i))
                .cloned(),
        }
    }

    /// 将当前 Git 页签与面板偏好写入工作区可持久化状态。
    pub(super) fn save_ui_prefs(&self, state: &mut WorkspaceUiState) {
        state.git_tabs = self
            .tabs
            .iter()
            .filter_map(|co| co.relative_path.to_str().map(str::to_owned))
            .collect();
        state.git_active = self
            .query
            .checkout
            .relative_path
            .to_str()
            .map(str::to_owned);
        state.git_refs_visible = self.layout.refs;
        state.git_split = self.layout.split;
        state.git_wrap = Some(self.layout.wrap);
        state.git_full = Some(self.layout.full);
        state.git_file_tree = self.file_tree_mode;
        state.git_detail_bottom = self.layout.bottom;
    }

    /// 按当前差异搜索框重新扫描命中区间（大小写不敏感，上限 10,000 条）。
    fn recompute_diff_find(&mut self, cx: &App) {
        self.diff_find.recompute(&self.detail.patch, cx);
    }

    /// 从提交引用集合构建分类排序后的结构化提交徽标映射（当前分支 > 工作树 > 本地 > 标签 > 远端）。
    fn build_badges(snapshot: &History, anchors: &[Anchor]) -> BTreeMap<Oid, Vec<RefBadge>> {
        let mut badges = BTreeMap::<Oid, Vec<RefBadge>>::new();
        let names = anchors
            .iter()
            .map(|a| a.name.as_str())
            .collect::<BTreeSet<_>>();
        let current_ref = match &snapshot.head {
            gitspace_domain::Head::Branch(name) => Some(format!("refs/heads/{name}")),
            gitspace_domain::Head::Detached(_) => None,
        };
        let worktree_refs: BTreeSet<String> = snapshot
            .occupied
            .iter()
            .filter_map(|occ| match occ.head.as_ref() {
                Some(gitspace_domain::Head::Branch(name)) => Some(format!("refs/heads/{name}")),
                _ => None,
            })
            .collect();
        for r in &snapshot.refs {
            if (names.is_empty() || names.contains(r.name.as_str()))
                && let Some(id) = &r.commit
                && r.symbolic.is_none()
            {
                let kind = if current_ref.as_deref() == Some(r.name.as_str()) {
                    RefBadgeKind::CurrentBranch
                } else if worktree_refs.contains(&r.name) {
                    RefBadgeKind::WorktreeBranch
                } else if r.name.starts_with("refs/heads/") {
                    RefBadgeKind::LocalBranch
                } else if r.name.starts_with("refs/tags/") {
                    RefBadgeKind::Tag
                } else {
                    RefBadgeKind::RemoteBranch
                };
                badges.entry(id.clone()).or_default().push(RefBadge {
                    kind,
                    label: r.short().into(),
                });
            }
        }
        for list in badges.values_mut() {
            list.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.label.cmp(&b.label)));
        }
        badges
    }

    /// 同检出刷新或切仓都不继承正在填写的操作及已弹出的核对，完整保留滚动与审阅上下文。
    fn save_tab(self) -> SavedTab {
        let location = self.location();
        let cached = Some(CachedRepo {
            snapshot: self.snapshot,
            status: self.status,
            graph: self.graph,
            graph_state: self.graph_state,
            tree: self.tree,
            action_records: self.action_records,
            authors: self.authors,
            max_lane: self.max_lane,
            badges: self.badges,
            detail: self.detail,
            mode: self.mode,
            repo_files_all: self.repo_files.all,
            repo_files_loaded_oid: self.repo_files.loaded_oid,
            repo_files_loaded: self.repo_files.loaded,
            repo_files_preview: self.repo_files.preview,
            repo_files_preview_lines: self.repo_files.preview_lines,
            quick_cmds: self.quick_cmds,
        });
        SavedTab {
            location,
            query: self.query,
            search: self.search,
            nav: self.nav,
            layout: self.layout,
            author: self.author,
            compare_base: self.compare_base,
            focused_ref_key: self.focused_ref_key,
            scroll: self.scroll,
            files_scroll: self.files_scroll,
            patch_scroll: self.patch_scroll,
            changes_filter: self.changes.filter,
            changes_folded_dirs: self.changes.folded_dirs,
            review_options: self.changes.options,
            staged_folded: self.changes.staged_folded,
            unstaged_folded: self.changes.unstaged_folded,
            generated_folded: self.changes.generated_folded,
            changes_scroll: self.changes.scroll,
            repo_files_search: self.repo_files.search,
            repo_files_folded: self.repo_files.folded,
            repo_files_selected: self.repo_files.selected,
            repo_files_list_scroll: self.repo_files.list_scroll,
            repo_files_preview_scroll: self.repo_files.preview_scroll,
            file_history: self.file_history,
            diff_find_open: self.diff_find.open,
            diff_find_input: self.diff_find.input,
            annotations: self.annotations,
            checkpoints_open: self.checkpoints.open,
            checkpoints_entries: self.checkpoints.entries,
            checkpoints_active_diff: self.checkpoints.active_diff,
            checkpoints_compare_from: self.checkpoints.compare_from,
            selected_req_id: self.selected_req_id,
            term_expanded: self.term.expanded,
            term_history: {
                let len = self.term.history.len();
                self.term.history[len.saturating_sub(30)..].to_vec()
            },
            cached,
        }
    }

    /// 受管树的写入只在原需求中批准。
    fn primary(&self) -> bool {
        self.snapshot.checkout.git_dir == self.snapshot.checkout.repo.common.path
    }

    /// 全局停靠命令取消临时放大，让中栏重新可用。
    pub(super) fn restore_columns(&mut self) {
        self.layout.focus_diff = false;
    }

    /// 明示检出身份、分支和 HEAD（根仓 `.` 映射为工作区目录名）。
    pub(super) fn title_with_root(&self, workspace_root: Option<&Path>) -> String {
        let h = &self.snapshot;
        let name = match workspace_root {
            Some(root) => super::format_repo_display(root, &h.checkout.relative_path),
            None => h.checkout.relative_path.display().to_string(),
        };
        format!(
            "Git   /   {}   ·   {}",
            name,
            h.oid.as_ref().map_or("无提交", Oid::short)
        )
    }

    /// 领先数只代表本地跟踪引用。
    pub(super) fn status(&self) -> String {
        let h = &self.snapshot;
        let up = self.status.upstream.as_deref().unwrap_or("无上游");
        let diff = self
            .status
            .ahead_behind
            .map_or(String::new(), |(a, b)| format!(" · 领先 {a}   落后 {b}"));
        let operation = self
            .status
            .operation
            .as_ref()
            .map_or(String::new(), |op| format!(" · {op}中"));
        format!(
            "本地跟踪 {up}{diff}{operation} · {} 条变更 · 已载入 {} 个提交 · {}",
            self.status.changes.len(),
            h.commits.len(),
            if self.primary() {
                "主检出"
            } else {
                "工作树"
            }
        )
    }

    /// 明示路径和变更内容搜索范围，普通输入继续使用即时筛选。
    fn search_request(&self, cx: &App) -> Option<(HistorySearch, String)> {
        let value = self.search.read(cx).value();
        let (mode, term) = value.split_once(':')?;
        let scope = match mode {
            "path" => HistorySearch::Path,
            "diff" => HistorySearch::Delta,
            _ => return None,
        };
        Some((scope, term.trim().to_owned()))
    }

    /// 解析全仓历史检索请求（支持 `path:`、`diff:`、`author:` 前缀或默认提交说明检索）。
    fn full_search_request(&self, cx: &App) -> Option<(FullHistorySearch, String)> {
        let value = self.search.read(cx).value();
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((prefix, rest)) = trimmed.split_once(':') {
            let term = rest.trim();
            if term.is_empty() {
                return None;
            }
            match prefix {
                "path" => return Some((FullHistorySearch::Path, term.to_owned())),
                "diff" => return Some((FullHistorySearch::Delta, term.to_owned())),
                "author" => return Some((FullHistorySearch::Author, term.to_owned())),
                _ => {}
            }
        }
        Some((FullHistorySearch::Message, trimmed.to_owned()))
    }

    /// 搜索主题、作者和完整对象，隐藏中间节点时不画错误连线。
    fn filter(&mut self, cx: &App) {
        let q = self.search.read(cx).value().trim().to_lowercase();
        let explicit = self.search_request(cx).is_some();
        self.visible = self
            .snapshot
            .commits
            .iter()
            .enumerate()
            .filter(|(_, c)| self.author.as_ref().is_none_or(|a| &c.author == a))
            .filter(|(_, c)| {
                if explicit {
                    return self
                        .found
                        .as_ref()
                        .is_some_and(|results| results.contains(&c.oid));
                }
                q.is_empty()
                    || c.subject.to_lowercase().contains(&q)
                    || c.body.to_lowercase().contains(&q)
                    || c.author.to_lowercase().contains(&q)
                    || c.oid.as_str().contains(&q)
                    || self.badges.get(&c.oid).is_some_and(|names| {
                        names.iter().any(|b| b.label.to_lowercase().contains(&q))
                    })
            })
            .map(|(i, _)| i)
            .collect();
        self.filtered_graph = if self.visible.len() == self.snapshot.commits.len() {
            Arc::new(vec![])
        } else {
            Arc::new(filtered_lanes(
                &self.snapshot.commits,
                &self.visible,
                &self.graph,
            ))
        };
        if self.mode == GitMode::History
            && self
                .detail
                .commit
                .is_some_and(|i| !self.visible.contains(&i))
        {
            self.detail = Details::default();
        }
    }

    /// 统一的查找命令，输入焦点不触发列表跳转。
    pub(super) fn in_history(&self) -> bool {
        self.mode == GitMode::History
    }

    /// 提交搜索或仓库文件过滤框聚焦。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if self.mode == GitMode::Files {
            self.repo_files
                .search
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else {
            self.search.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// 只替用户填入唯一已知的名称，多个远端时等待用户指定。
    fn input(
        h: &History,
        q: &Query,
        action: GitAction,
        w: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> Entity<InputState> {
        use GitAction::*;
        let anchor = match q.anchors.as_slice() {
            [a] => a.name.as_str(),
            _ => "",
        };
        let value = match action {
            CommitIndex => "",
            AmendCommit => h
                .oid
                .as_ref()
                .and_then(|id| h.commits.iter().find(|c| &c.oid == id))
                .map_or("", |c| c.subject.as_str()),
            Fetch | Push | Pull if h.remotes.len() == 1 => &h.remotes[0],
            Switch | DeleteBranch => anchor.strip_prefix("refs/heads/").unwrap_or(""),
            DeleteTag => anchor.strip_prefix("refs/tags/").unwrap_or(""),
            ApplyStash | DropStash | PopStash if h.stashes.iter().any(|s| s.selector == anchor) => {
                anchor
            }
            _ => "",
        };
        cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(action.parameter().unwrap_or(""))
                .default_value(value.to_owned())
        })
    }
}

/// 异步定位工作树或分支最新提交后在 `Response::Loaded` 中的回填参数。
pub(super) struct LocateHint {
    /// 左侧引用栏应高亮的行键（如 `trees/0` 或 `refs/heads/main`）。
    pub(super) ref_key: Option<String>,
    /// 加载完成后强制将目标提交滚动至列表中部（必要时清空不匹配的提交筛选）。
    pub(super) center_commit: bool,
    /// 定位结果的可选状态栏回执。
    pub(super) receipt: Option<String>,
}

/// 只接受窗口原请求的结果，不在 GUI 线程执行 Git。
pub(super) enum Response {
    Choices(Vec<CheckoutIdentity>),
    /// 启动恢复本工作区上次打开的多仓/工作树页签。
    RestoredTabs {
        tabs: Vec<CheckoutIdentity>,
        active: CheckoutIdentity,
    },
    Loaded {
        query: Box<Query>,
        snapshot: Arc<History>,
        graph: Vec<GraphLane>,
        graph_state: GraphState,
        tree: Vec<TreeRow>,
        action_records: Vec<gitspace_workspace::ActionRecord>,
        authors: Arc<Vec<(String, usize)>>,
        max_lane: usize,
        location: Option<Location>,
        annotations: Vec<gitspace_workspace::GitLineAnnotation>,
        managed_review: Option<(String, Vec<gitspace_application::review::Note>)>,
        silent: bool,
        locate: Option<LocateHint>,
    },
    /// 游离提交不在可加载历史范围内时的非破坏性提示。
    LocateMissed(String),
    MoreCommits {
        checkout: CheckoutIdentity,
        anchors: Vec<Anchor>,
        excluded_ref_names: BTreeSet<String>,
        new_commits: Vec<Commit>,
        more_lanes: Vec<GraphLane>,
        has_more: bool,
        graph_state: GraphState,
        max_lane: usize,
    },
    MoreError {
        checkout: CheckoutIdentity,
        anchors: Vec<Anchor>,
        error: String,
    },
    CommitFiles {
        checkout: CheckoutIdentity,
        commit: Option<usize>,
        commit_oid: Option<Oid>,
        parent: usize,
        compare: Option<(Oid, Oid)>,
        restore_file: Option<Change>,
        files: Arc<Vec<Change>>,
        mode: GitMode,
    },
    RepoFiles {
        checkout: CheckoutIdentity,
        oid: Option<Oid>,
        files: Arc<Vec<PathBuf>>,
    },
    RepoFilePreview {
        checkout: CheckoutIdentity,
        path: PathBuf,
        preview: gitspace_workspace::RepoFilePreview,
        syntax_cache: Option<(syntax::Lang, u8, Arc<Vec<syntax::LineTokens>>)>,
    },
    WorktreeResolved(CheckoutIdentity),
    /// 主检出未提交变更迁移至新工作树完成后，弹出提示并自动切至新工作树页签的「工作区变更」视图。
    WorktreeMigrated {
        checkout: CheckoutIdentity,
        message: String,
    },
    Patch {
        checkout: CheckoutIdentity,
        change: Change,
        row: usize,
        patch: Box<Patch>,
        cacheable: bool,
        working_stamp: Option<(u64, i128)>,
    },
    Origins {
        checkout: CheckoutIdentity,
        file: Change,
        oid: Option<Oid>,
        origins: Arc<Vec<LineOrigin>>,
    },
    RepoFileOrigins {
        checkout: CheckoutIdentity,
        path: PathBuf,
        oid: Option<Oid>,
        origins: Arc<Vec<LineOrigin>>,
    },
    FileHistory {
        checkout: CheckoutIdentity,
        path: PathBuf,
        commits: Vec<Commit>,
    },
    FileHistoryFiles {
        checkout: CheckoutIdentity,
        files: Vec<Change>,
        target_path: PathBuf,
    },
    Found(CheckoutIdentity, HistorySearch, String, BTreeSet<Oid>),
    /// 全仓历史检索返回。
    FullSearchFound {
        checkout: CheckoutIdentity,
        mode: FullHistorySearch,
        term: String,
        commits: Vec<Commit>,
        truncated: bool,
    },
    Impact(Box<ActionPlan>),
    StatusRefreshed {
        checkout: CheckoutIdentity,
        status: gitspace_domain::history::Status,
        message: String,
        affected_path: Option<PathBuf>,
        was_staged: Option<bool>,
    },
    /// 异步读取指定文件差异后回填剪贴板（用于右键复制未当前打开文件的差异）。
    CopiedText {
        text: String,
        receipt: String,
    },
    Executed {
        checkout: CheckoutIdentity,
        result: Result<String, String>,
    },
    /// 执行成功且已复用单次后态快照组装 `Response::Loaded`，原地刷新视图避免二次 `open_git`。
    ExecutedLoaded {
        checkout: CheckoutIdentity,
        message: String,
        loaded: Box<Response>,
    },
    /// 受管需求工作树新建批注同步写入 `review-notes.md` 后回填关联 ID。
    AnnotationSynced {
        checkout: CheckoutIdentity,
        local_id: gitspace_application::review::Uuid,
        req_id: String,
        note_id: gitspace_application::review::Uuid,
    },
    /// 批注同步或核销失败（保留本地批注并记录失败/分歧状态以便重试）。
    AnnotationSyncFailed {
        checkout: CheckoutIdentity,
        local_id: gitspace_application::review::Uuid,
        message: String,
        diverged: bool,
    },
    /// 批注同步或核销的受控提示（失败时保留本地批注，不丢失用户输入）。
    AnnotationSyncNotice {
        checkout: CheckoutIdentity,
        message: String,
    },
    /// 异步读取线性变基提交链后打开编排弹窗。
    RebaseEditorLoaded {
        checkout: CheckoutIdentity,
        base: Oid,
        commits: Vec<(Oid, String, bool)>,
    },
    /// 异步读取储藏文件列表后打开预览弹窗。
    StashPreviewLoaded {
        checkout: CheckoutIdentity,
        selector: String,
        changes: Vec<Change>,
    },
    /// 异步读取三方冲突快照后打开冲突工作台弹窗。
    ConflictEditorLoaded {
        checkout: CheckoutIdentity,
        path: PathBuf,
        op_external: bool,
        three_way: Box<gitspace_workspace::ConflictThreeWay>,
    },
    /// 异步读取当前检出编码检查点列表。
    CheckpointsLoaded {
        checkout: CheckoutIdentity,
        items: Vec<gitspace_domain::checkpoints::CheckpointEntry>,
    },
    /// 手动保存编码检查点完成。
    CheckpointCreated {
        checkout: CheckoutIdentity,
        outcome: gitspace_application::checkpoints::CaptureCheckpointOutcome,
    },
    /// 检查点差异清单加载完成。
    CheckpointDiffLoaded {
        checkout: CheckoutIdentity,
        result: gitspace_application::checkpoints::CheckpointDiffResult,
    },
}

impl Response {
    /// 与现有后台调度共用同一个请求票据。
    fn outcome(self) -> Outcome {
        Outcome::Git(Box::new(self))
    }
}

/// 判断检出位置是否匹配外部刷新信号传入的仓库相对路径、目录短名或完整路径提示。
pub(super) fn checkout_matches_hint(co: &CheckoutIdentity, hint: &str) -> bool {
    let trimmed = hint.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return true;
    }
    let rel = co.relative_path.display().to_string();
    if rel == trimmed || rel.ends_with(&format!("/{trimmed}")) {
        return true;
    }
    if co
        .relative_path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name == trimmed)
    {
        return true;
    }
    let common_s = co.repo.common.path.display().to_string();
    let hint_path = Path::new(trimmed);
    if hint_path.is_absolute()
        && let Some(parent) = co.repo.common.path.parent()
    {
        let parent_s = parent.display().to_string();
        if trimmed == parent_s || common_s.starts_with(trimmed) {
            return true;
        }
    }
    false
}

/// 统一组装 `Response::Loaded` 快照数据，供 `open_git` 与 `run_action` 后态原地复用。
#[allow(clippy::too_many_arguments)]
fn assemble_loaded_response(
    db: &LocalRegistry,
    reader: &LocalWorkspace,
    query: Query,
    snapshot: Arc<History>,
    location: Option<Location>,
    ws_key: Option<WorkspaceKey>,
    ref_prefs: &WorkspaceUiState,
    silent: bool,
    locate: Option<LocateHint>,
) -> io::Result<Response> {
    let mut graph_state = GraphState::new();
    let graph = graph_state.push_commits(&snapshot.commits);
    let max_lane = graph_state.max_lane();
    let authors = compute_authors(&snapshot.commits);
    let (records, annotations) = gitspace_workspace::facade::load_checkout_records_and_annotations(
        db,
        reader,
        &snapshot.checkout,
        ws_key,
    )?;
    let managed_review = reader
        .list_checkout_review_notes(&snapshot.checkout)
        .ok()
        .flatten();
    let refs = tree_with_prefs(&snapshot, records.clone(), ref_prefs);
    Ok(Response::Loaded {
        query: Box::new(query),
        snapshot,
        graph,
        graph_state,
        tree: refs,
        action_records: records,
        authors,
        max_lane,
        location,
        annotations,
        managed_review,
        silent,
        locate,
    })
}

impl WorkspacePreview {
    /// 导轨分派前统一检查未保存表单和模态框；切换一级视图保留其他视图内存状态。
    pub(super) fn navigate_view(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !self.may_switch_view() || w.has_active_dialog(cx) {
            return;
        }
        let target = match index {
            0 => PrimaryView::Overview,
            1 => PrimaryView::Work,
            2 => PrimaryView::Git,
            3 => PrimaryView::Ops,
            4 => PrimaryView::Documents,
            5 => PrimaryView::Mcp,
            6 => PrimaryView::Settings,
            _ => return,
        };
        if target == self.active_view && self.selection.is_none() && self.policy.is_none() {
            return;
        }
        self.selection = None;
        self.policy = None;
        self.error = None;
        self.set_active_view(target, cx);
        match target {
            PrimaryView::Overview => {
                self.focus_if_active(w, cx);
            }
            PrimaryView::Work => {
                if self.board.is_none() {
                    self.read_work(false, w, cx);
                } else {
                    self.focus_if_active(w, cx);
                }
            }
            PrimaryView::Git => {
                if self.git.is_some() {
                    if self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                    {
                        self.refresh_changes_context(w, cx);
                    }
                    self.focus_if_active(w, cx);
                } else {
                    self.restore_or_pick_git(w, cx);
                }
            }
            PrimaryView::Ops => {
                if self.ops.is_some() {
                    self.focus_if_active(w, cx);
                } else {
                    self.open_ops(w, cx);
                }
            }
            PrimaryView::Documents => {
                if self.desk.is_some() {
                    self.focus_if_active(w, cx);
                } else {
                    self.open_documents(w, cx);
                }
            }
            PrimaryView::Mcp => {
                if self.mcp.is_some() {
                    self.focus_if_active(w, cx);
                } else {
                    self.open_mcp(w, cx);
                }
            }
            PrimaryView::Settings => {
                self.open_settings(w, cx);
            }
        }
        let _ = self.ingest_external_refresh_signal(cx);
        self.flush_pending_refreshes(w, cx);
        cx.notify();
    }

    /// 解析检出所属物理仓的规范化键（主仓相对路径），使主仓与各工作树共享同一套分支显隐配置。
    pub(super) fn canonical_repo_key(&self, checkout: &CheckoutIdentity) -> Option<String> {
        if let Some(profile) = &self.session.profile
            && let Some(primary) = profile
                .repositories
                .iter()
                .find(|co| co.repo == checkout.repo)
            && let Some(s) = primary.relative_path.to_str()
        {
            return Some(s.to_owned());
        }
        checkout.relative_path.to_str().map(str::to_owned)
    }

    /// 返回当前工作区偏好的提交历史分页大小（钳制在 50..=1000）。
    pub(super) fn default_page_size(&self) -> usize {
        self.ui_state.git_page_size.clamp(50, 1000)
    }

    /// 构造带持久化分支显隐筛选状态的初始查询（合并工作区默认规则与仓库级显隐配置）。
    pub(super) fn query_for_checkout(&self, checkout: CheckoutIdentity) -> Query {
        let mut q = Query::with_limit(checkout, self.default_page_size());
        let canonical = self.canonical_repo_key(&q.checkout);
        let legacy = q.checkout.relative_path.to_str();
        let mut excluded: BTreeSet<String> = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .iter()
            .filter(|r| !r.is_empty())
            .cloned()
            .collect();
        if let Some(ref key) = canonical {
            if let Some(hidden) = self
                .ui_state
                .git_ref_hidden_refs
                .get(key)
                .filter(|v| !v.is_empty())
            {
                excluded.extend(hidden.iter().cloned());
            } else if let Some(leg) = legacy
                && leg != key.as_str()
                && let Some(hidden) = self
                    .ui_state
                    .git_ref_hidden_refs
                    .get(leg)
                    .filter(|v| !v.is_empty())
            {
                excluded.extend(hidden.iter().cloned());
            }
            if let Some(prefixes) = self
                .ui_state
                .git_ref_hidden_prefixes
                .get(key)
                .filter(|v| !v.is_empty())
            {
                excluded.extend(prefixes.iter().cloned());
            }
        }
        if !excluded.is_empty() {
            q.excluded_ref_names = excluded;
        } else if let Some(ref key) = canonical {
            if let Some(names) = self.ui_state.git_ref_anchors.get(key) {
                q.pending_anchor_names = names.clone();
            } else if let Some(leg) = legacy
                && leg != key.as_str()
                && let Some(names) = self.ui_state.git_ref_anchors.get(leg)
            {
                q.pending_anchor_names = names.clone();
            }
        }
        q
    }

    /// 持久化指定检出所属仓库的分支显隐筛选状态（精确引用与目录前缀分开保存，并清理旧工作树键）。
    pub(super) fn save_git_ref_filter(
        &mut self,
        checkout: &CheckoutIdentity,
        included: Vec<String>,
        excluded: BTreeSet<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.canonical_repo_key(checkout) else {
            return;
        };
        if let Some(leg) = checkout.relative_path.to_str()
            && leg != key.as_str()
        {
            self.ui_state.git_ref_hidden_refs.remove(leg);
            self.ui_state.git_ref_anchors.remove(leg);
        }
        if !excluded.is_empty() {
            self.ui_state.git_ref_anchors.remove(&key);
            let ws_rules: BTreeSet<String> = self
                .ui_state
                .git_workspace_hidden_ref_rules
                .iter()
                .cloned()
                .collect();
            let mut exact = Vec::new();
            let mut prefixes = Vec::new();
            for rule in excluded {
                if ws_rules.contains(&rule) {
                    continue;
                }
                if rule.ends_with('/') {
                    prefixes.push(rule);
                } else {
                    exact.push(rule);
                }
            }
            if exact.is_empty() {
                self.ui_state.git_ref_hidden_refs.remove(&key);
            } else {
                self.ui_state.git_ref_hidden_refs.insert(key.clone(), exact);
            }
            if prefixes.is_empty() {
                self.ui_state.git_ref_hidden_prefixes.remove(&key);
            } else {
                self.ui_state.git_ref_hidden_prefixes.insert(key, prefixes);
            }
        } else if !included.is_empty() {
            self.ui_state.git_ref_hidden_refs.remove(&key);
            self.ui_state.git_ref_hidden_prefixes.remove(&key);
            self.ui_state.git_ref_anchors.insert(key, included);
        } else {
            self.ui_state.git_ref_anchors.remove(&key);
            self.ui_state.git_ref_hidden_refs.remove(&key);
            self.ui_state.git_ref_hidden_prefixes.remove(&key);
        }
        self.persist_ui_state(cx);
    }

    /// 将当前仓库生效的分支隐藏规则提升为工作区默认规则，供工作区内全部仓库继承。
    pub(super) fn promote_ref_filter_to_workspace(
        &mut self,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let current = p.query.excluded_ref_names.clone();
        if current.is_empty() {
            cx.emit(WorkspaceEvent::Notify {
                level: spatial::NotifyLevel::Warning,
                title: "无可用隐藏规则".into(),
                message: "请先在左侧引用栏通过眼睛图标隐藏分支或目录，再保存为工作区默认。".into(),
                action: spatial::NotifyAction::None,
            });
            return;
        }
        let mut merged: BTreeSet<String> = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .iter()
            .cloned()
            .collect();
        merged.extend(current);
        let count = merged.len();
        self.ui_state.git_workspace_hidden_ref_rules = merged.into_iter().collect();
        self.persist_ui_state(cx);
        self.rebuild_ref_tree(cx);
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Success,
            title: "已保存为工作区默认".into(),
            message: format!("共 {count} 条隐藏规则，工作区内全部仓库与工作树自动继承。"),
            action: spatial::NotifyAction::None,
        });
    }

    /// 切换单条工作区级分支/目录隐藏规则（存在则移除，不存在则添加），并按当前视图决定是否静默刷新历史。
    pub(super) fn toggle_workspace_hidden_ref_rule(
        &mut self,
        rule: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = rule.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let silent = self.active_view != PrimaryView::Git;
        let exists = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .iter()
            .any(|r| r == &trimmed);
        if !exists && let Some(p) = &self.git {
            let mut trial = p.query.excluded_ref_names.clone();
            if trimmed.ends_with('/') {
                trial.retain(|r| !r.starts_with(&trimmed));
            }
            trial.insert(trimmed.clone());
            let any_visible = p.tree.iter().any(|x| {
                x.key.starts_with("refs/")
                    && x.target.as_ref().is_some_and(|a| {
                        !gitspace_workspace::ref_matches_exclusion(&a.name, &trial)
                    })
            });
            if !any_visible {
                cx.emit(WorkspaceEvent::Notify {
                    level: spatial::NotifyLevel::Warning,
                    title: "需保留至少一个可见引用".into(),
                    message: "当前仓库应用该规则后将无可见引用，未加入工作区隐藏规则。".into(),
                    action: spatial::NotifyAction::None,
                });
                return;
            }
        }
        let added = if exists {
            self.ui_state
                .git_workspace_hidden_ref_rules
                .retain(|r| r != &trimmed);
            for list in self.ui_state.git_ref_hidden_refs.values_mut() {
                list.retain(|r| r != &trimmed);
            }
            self.ui_state
                .git_ref_hidden_refs
                .retain(|_, v| !v.is_empty());
            for list in self.ui_state.git_ref_hidden_prefixes.values_mut() {
                list.retain(|r| r != &trimmed);
            }
            self.ui_state
                .git_ref_hidden_prefixes
                .retain(|_, v| !v.is_empty());
            false
        } else {
            if trimmed.ends_with('/') {
                self.ui_state
                    .git_workspace_hidden_ref_rules
                    .retain(|r| !r.starts_with(&trimmed));
            }
            self.ui_state
                .git_workspace_hidden_ref_rules
                .push(trimmed.clone());
            true
        };
        self.persist_ui_state(cx);
        if let Some(p) = &self.git {
            let mut q = p.query.clone();
            if added {
                if trimmed.ends_with('/') {
                    q.excluded_ref_names.retain(|r| !r.starts_with(&trimmed));
                }
                q.excluded_ref_names.insert(trimmed.clone());
                q.anchors.clear();
                q.pending_anchor_names.clear();
            } else {
                q.excluded_ref_names.remove(&trimmed);
            }
            q.limit = self.default_page_size();
            self.open_git_with_silence(q.for_refresh(), silent, w, cx);
        }
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: if added {
                "已加入工作区隐藏规则"
            } else {
                "已移除工作区隐藏规则"
            }
            .into(),
            message: trimmed,
            action: spatial::NotifyAction::None,
        });
    }

    /// 清空全部工作区级分支/目录隐藏规则，并同步清理各仓库映射中遗留的同名规则与当前视图筛选。
    pub(super) fn clear_workspace_hidden_ref_rules(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let removed: BTreeSet<String> = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .drain(..)
            .collect();
        if removed.is_empty() {
            return;
        }
        let silent = self.active_view != PrimaryView::Git;
        for list in self.ui_state.git_ref_hidden_refs.values_mut() {
            list.retain(|r| !removed.contains(r));
        }
        self.ui_state
            .git_ref_hidden_refs
            .retain(|_, v| !v.is_empty());
        for list in self.ui_state.git_ref_hidden_prefixes.values_mut() {
            list.retain(|r| !removed.contains(r));
        }
        self.ui_state
            .git_ref_hidden_prefixes
            .retain(|_, v| !v.is_empty());
        self.persist_ui_state(cx);
        if let Some(p) = &self.git {
            let mut q = p.query.clone();
            for r in &removed {
                q.excluded_ref_names.remove(r);
            }
            q.limit = self.default_page_size();
            self.open_git_with_silence(q.for_refresh(), silent, w, cx);
        }
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: "已清空工作区默认隐藏规则".into(),
            message: "各仓库可重新按需隐藏或继承。".into(),
            action: spatial::NotifyAction::None,
        });
    }

    /// 首次进入 Git 视图时优先恢复本区上次打开的多仓/工作树页签（含关联工作树），否则弹出选仓列表。
    pub(super) fn restore_or_pick_git(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.session.profile.clone() else {
            return;
        };
        let mut saved_tabs = self.ui_state.git_tabs.clone();
        let saved_active = self.ui_state.git_active.clone();
        if let Some(ref act) = saved_active
            && !saved_tabs.iter().any(|t| t == act)
        {
            saved_tabs.push(act.clone());
        }
        if saved_tabs.is_empty() {
            self.pick_checkout(w, cx);
            return;
        }
        let primaries = profile.repositories.clone();
        let ws_root = profile.workspace.root.path.clone();
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitLocate,
            "恢复 Git 页签",
            Some(format!("restore-tabs:{}", profile.workspace.key.0)),
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog, cancel);
                let mut resolved: Vec<CheckoutIdentity> = Vec::new();
                let mut seen_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
                let mut active: Option<CheckoutIdentity> = None;
                for rel in &saved_tabs {
                    if let Some(co) = primaries
                        .iter()
                        .find(|r| r.relative_path.to_str() == Some(rel.as_str()))
                        .cloned()
                    {
                        if seen_git_dirs.insert(co.git_dir.clone()) {
                            if saved_active.as_deref() == Some(rel.as_str()) {
                                active = Some(co.clone());
                            }
                            resolved.push(co);
                        }
                        continue;
                    }
                    let abs = ws_root.join(rel);
                    if !abs.exists() {
                        continue;
                    }
                    for primary in &primaries {
                        if let Ok(co) = reader.resolve_worktree(primary, &abs) {
                            if seen_git_dirs.insert(co.git_dir.clone()) {
                                if saved_active.as_deref() == Some(rel.as_str()) {
                                    active = Some(co.clone());
                                }
                                resolved.push(co);
                            }
                            break;
                        }
                    }
                }
                if let Some(first) = resolved.first().cloned() {
                    let chosen = active.unwrap_or(first);
                    Ok(Response::RestoredTabs {
                        tabs: resolved,
                        active: chosen,
                    }
                    .outcome())
                } else if primaries.len() == 1 {
                    let items = Self::ordered_checkout_items(
                        &db,
                        &reader,
                        profile.workspace.key,
                        &primaries,
                        &ws_root,
                    );
                    Ok(Response::Choices(items).outcome())
                } else {
                    let items = Self::registered_repo_choices(&primaries);
                    Ok(Response::Choices(items).outcome())
                }
            },
        );
    }

    /// 返回仅含已登记主仓库的去重列表（不混入 `.worktrees/` 关联工作树，工作树在单仓内切换）。
    fn registered_repo_choices(primaries: &[CheckoutIdentity]) -> Vec<CheckoutIdentity> {
        let mut items = vec![];
        let mut seen_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for primary in primaries {
            if seen_git_dirs.insert(primary.git_dir.clone()) {
                items.push(primary.clone());
            }
        }
        items
    }

    /// 按工作区 `checkout.default` 规则为单仓自动打开解析默认检出项（去重）。
    fn ordered_checkout_items(
        db: &LocalRegistry,
        reader: &LocalWorkspace,
        ws_key: gitspace_domain::WorkspaceKey,
        primaries: &[CheckoutIdentity],
        ws_root: &Path,
    ) -> Vec<CheckoutIdentity> {
        let pol = db.load_effective_policy_checked(ws_key).unwrap_or_default();
        let mut items = vec![];
        let mut seen_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for primary in primaries {
            let rel = primary.relative_path.display().to_string();
            let tpl_path = gitspace_domain::policy::resolved_template_path(&pol, &rel);
            let default_spec = gitspace_domain::policy::resolved_default_checkout(&pol, &rel);
            if let Ok(opts) =
                reader.repo_checkout_options_with_template(primary, tpl_path.as_deref())
                && !opts.is_empty()
            {
                let primary_abs = ws_root.join(&primary.relative_path);
                let idx = gitspace_workspace::pick_default_checkout(
                    &primary_abs,
                    Some(ws_root),
                    &opts,
                    default_spec.as_deref(),
                );
                if let Some(chosen) = opts.get(idx) {
                    let chosen_co = if chosen.is_primary {
                        Ok(primary.clone())
                    } else {
                        reader.resolve_worktree(primary, &chosen.path)
                    };
                    if let Ok(co) = chosen_co
                        && seen_git_dirs.insert(co.git_dir.clone())
                    {
                        items.push(co);
                    }
                }
            }
            if seen_git_dirs.insert(primary.git_dir.clone()) {
                items.push(primary.clone());
            }
            if let Ok(scope) = reader.managed(primary) {
                for b in scope {
                    if seen_git_dirs.insert(b.checkout.git_dir.clone()) {
                        items.push(b.checkout);
                    }
                }
            }
        }
        items
    }

    /// 初次进入有多个仓时先选已登记主仓（不混入关联工作树），离线仓不能妨碍打开其他仓。
    pub(super) fn pick_checkout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        let items = Self::registered_repo_choices(&profile.repositories);
        self.show_choices(items, w, cx);
    }

    /// 选择范围限原窗口内已登记的主仓库；关联工作树可在打开仓库后经侧栏或工具栏「工作树」切换。
    fn show_choices(
        &mut self,
        checkouts: Vec<CheckoutIdentity>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let [only] = checkouts.as_slice() {
            self.open_or_switch_git(self.query_for_checkout(only.clone()), w, cx);
            return;
        }
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);
        let open_commons: BTreeSet<PathBuf> = self
            .git
            .as_ref()
            .map(|p| p.tabs.iter().map(|t| t.repo.common.path.clone()).collect())
            .unwrap_or_default();
        let filter_input = (checkouts.len() > 6).then(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("筛选已登记仓库名或相对路径…"))
        });
        let filter_sub = filter_input.as_ref().map(|inp| {
            cx.subscribe(inp, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
        });
        let filter_holder = std::rc::Rc::new(filter_sub);
        w.open_dialog(cx, move |dialog, _, cx| {
            let _keep_sub = filter_holder.clone();
            let needle = filter_input
                .as_ref()
                .map(|inp| inp.read(cx).value().trim().to_ascii_lowercase())
                .unwrap_or_default();
            let mut rows_col = v_flex().w_full().min_w_0().gap_0p5();
            let mut shown = 0usize;
            for (i, item) in checkouts.iter().enumerate() {
                let rel_raw = item.relative_path.display().to_string();
                let display = match &ws_root {
                    Some(root) => super::format_repo_display(root, &item.relative_path),
                    None => rel_raw.clone(),
                };
                if !needle.is_empty()
                    && !display.to_ascii_lowercase().contains(&needle)
                    && !rel_raw.to_ascii_lowercase().contains(&needle)
                {
                    continue;
                }
                shown += 1;
                let chosen = item.clone();
                let owner = owner.clone();
                let is_open = open_commons.contains(&item.repo.common.path);
                let show_sub = rel_raw != display && !rel_raw.is_empty() && rel_raw != ".";
                let tip = if show_sub {
                    format!("{display}\n{rel_raw}")
                } else {
                    display.clone()
                };
                rows_col = rows_col.child(
                    shell::row(("pick", i), false, false, cx)
                        .h(if show_sub { px(42.) } else { px(34.) })
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(
                            shell::icon("folder-git-2")
                                .size(px(14.))
                                .flex_shrink_0()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(display),
                                )
                                .when(show_sub, |c| {
                                    c.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(crate::themes::type_scale(cx).caption)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_color(cx.theme().muted_foreground)
                                            .child(rel_raw),
                                    )
                                }),
                        )
                        .when(is_open, |r| {
                            r.child(shell::badge("已打开", shell::Tone::Primary, cx))
                        })
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = owner.update(cx, |view, cx| {
                                if ticket == view.ticket && view.may_switch_view() {
                                    let q = view.query_for_checkout(chosen.clone());
                                    view.open_or_switch_git(q, w, cx)
                                }
                            });
                        }),
                );
            }
            if shown == 0 {
                rows_col = rows_col.child(
                    div()
                        .w_full()
                        .py_6()
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("未找到匹配的已登记仓库"),
                );
            }
            let list = div()
                .id("pick-checkout")
                .w_full()
                .max_h(px(410.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(rows_col);
            let mut body = v_flex().w_full().min_w_0().gap_2();
            if let Some(inp) = &filter_input {
                body = body.child(Input::new(inp).small());
            }
            body = body.child(list);
            dialog
                .title("选择已登记的仓库")
                .width(px(540.))
                .child(
                    div()
                        .w_full()
                        .pb_1p5()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("仅列出已登记主仓；关联工作树可在打开仓库后经侧栏或工具栏「工作树」切换。"),
                )
                .child(body)
        });
    }

    /// 收起后台页签不操作仓库。重新进入显式保留多分支选择，过期引用允许关闭后重新选仓。
    fn close_git_tab(&mut self, co: &CheckoutIdentity, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && !Self::same_checkout(&p.query.checkout, co)
        {
            p.inactive
                .retain(|t| !Self::same_checkout(&t.query.checkout, co));
            p.tabs.retain(|t| !Self::same_checkout(t, co));
            let board = self.board.as_ref();
            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
            for tab in &p.tabs {
                let head = Self::head_for_tab(p, tab);
                if let Some((id, _)) = resolve_req_for_checkout(board, tab, head) {
                    *counts.entry(id).or_insert(0) += 1;
                }
            }
            p.collapsed_tab_groups
                .retain(|id| counts.get(id).copied().unwrap_or(0) >= 2);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 折叠或展开指定需求的页签组。
    pub(super) fn toggle_git_tab_group(&mut self, req_id: &str, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            if !p.collapsed_tab_groups.remove(req_id) {
                p.collapsed_tab_groups.insert(req_id.to_owned());
            }
            cx.notify();
        }
    }

    /// 关闭指定需求页签组内全部非当前激活的工作树页签，不足 2 项时自动解散组折叠状态。
    pub(super) fn close_git_tab_group(&mut self, req_id: &str, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            let board = self.board.as_ref();
            let active = p.query.checkout.clone();
            let to_close: Vec<CheckoutIdentity> = p
                .tabs
                .iter()
                .filter(|tab| !Self::same_checkout(tab, &active))
                .filter(|tab| {
                    let head = Self::head_for_tab(p, tab);
                    resolve_req_for_checkout(board, tab, head).is_some_and(|(id, _)| id == req_id)
                })
                .cloned()
                .collect();
            if to_close.is_empty() {
                return;
            }
            p.inactive.retain(|t| {
                !to_close
                    .iter()
                    .any(|c| Self::same_checkout(c, &t.query.checkout))
            });
            p.tabs
                .retain(|t| !to_close.iter().any(|c| Self::same_checkout(c, t)));
            p.collapsed_tab_groups.remove(req_id);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 解析指定检出页签的已知 HEAD（优先当前快照，其次后台缓存快照）。
    fn head_for_tab<'a>(
        p: &'a GitPage,
        co: &CheckoutIdentity,
    ) -> Option<&'a gitspace_domain::Head> {
        if Self::same_checkout(co, &p.query.checkout) {
            Some(&p.snapshot.head)
        } else {
            p.inactive
                .iter()
                .find(|t| Self::same_checkout(&t.query.checkout, co))
                .and_then(|t| t.cached.as_ref())
                .map(|c| &c.snapshot.head)
        }
    }

    /// 获取某页签对应的需求组信息（供渲染与右键菜单使用）。
    pub(super) fn checkout_req_group(
        &self,
        p: &GitPage,
        co: &CheckoutIdentity,
    ) -> Option<(String, String)> {
        let head = Self::head_for_tab(p, co);
        resolve_req_for_checkout(self.board.as_ref(), co, head)
    }

    /// 统一创建子状态订阅并组装 `GitPage`，避免页签切换与异步加载重复维护字段初始化。
    fn assemble_git_page(
        &mut self,
        init: GitPageInit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> GitPage {
        let events = self.subscribe_git_search(&init.search, w, cx);
        let action_kind = GitAction::Fetch;
        let parameter = GitPage::input(&init.snapshot, &init.query, action_kind, w, cx);
        let changes_filter_sub = self.subscribe_changes_filter(&init.changes_filter, cx);
        let mut changes = ChangesPaneState::new(init.changes_filter, changes_filter_sub);
        changes.folded_dirs = init.changes_folded_dirs;
        changes.options = init.review_options;
        changes.staged_folded = init.staged_folded;
        changes.unstaged_folded = init.unstaged_folded;
        changes.generated_folded = init.generated_folded;
        changes.scroll = init.changes_scroll;
        let generated_files = match self.workspace_key().and_then(|key| {
            let db = self.workspace_db().ok()?;
            Some((key, db))
        }) {
            Some((key, db)) => match db.load_effective_policy_checked(key) {
                Ok(pol) => {
                    let rel = init.query.checkout.relative_path.display().to_string();
                    gitspace_domain::policy::resolved_generated_files(&pol, &rel)
                }
                Err(e) => {
                    self.error = Some(format!("读取生效策略失败：{e}"));
                    vec![]
                }
            },
            None => vec![],
        };
        let repo_files_search = init.repo_files_search.unwrap_or_else(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("搜索仓库文件路径…"))
        });
        let repo_files_sub = self.subscribe_repo_files_search(&repo_files_search, cx);
        let mut repo_files = RepoFilesState::new(repo_files_search, repo_files_sub);
        repo_files.folded = init.repo_files_folded;
        repo_files.selected = init.repo_files_selected;
        repo_files.list_scroll = init.repo_files_list_scroll;
        repo_files.preview_scroll = init.repo_files_preview_scroll;
        repo_files.all = init.repo_files_all;
        repo_files.loaded_oid = init.repo_files_loaded_oid;
        repo_files.loaded = init.repo_files_loaded;
        repo_files.preview = init.repo_files_preview;
        repo_files.preview_lines = init.repo_files_preview_lines;
        if repo_files.loaded {
            repo_files.filter(cx);
        }
        let diff_find_input = init.diff_find_input.unwrap_or_else(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("在差异内容中查找…"))
        });
        let diff_find_sub = self.subscribe_diff_find(&diff_find_input, cx);
        let mut diff_find = DiffFindState::new(diff_find_input, diff_find_sub);
        diff_find.open = init.diff_find_open;
        if diff_find.open {
            diff_find.recompute(&init.detail.patch, cx);
        }
        GitPage {
            query: init.query,
            tabs: init.tabs,
            inactive: init.inactive,
            collapsed_tab_groups: init.collapsed_tab_groups,
            snapshot: init.snapshot,
            status: init.status,
            tree: init.tree,
            tree_version: 1,
            action_records: init.action_records,
            nav: init.nav,
            layout: init.layout,
            badges: init.badges,
            authors: init.authors,
            max_lane: init.max_lane,
            found: None,
            author: init.author,
            compare_base: init.compare_base,
            file_tree_mode: init.file_tree_mode,
            folded_dirs: BTreeSet::new(),
            page_error: None,
            commit_msg_expanded: false,
            focused_ref_key: init.focused_ref_key,
            graph: init.graph,
            graph_state: init.graph_state,
            filtered_graph: Arc::new(vec![]),
            full_search: None,
            mode: init.mode,
            search: init.search,
            _events: events,
            visible: vec![],
            detail: init.detail,
            scroll: init.scroll,
            files_scroll: init.files_scroll,
            patch_scroll: init.patch_scroll,
            commit_msg: init.commit_msg,
            commit_amend: init.commit_amend,
            file_history: init.file_history,
            quick_cmds: init.quick_cmds,
            selected_req_id: init.selected_req_id,
            action_modal: ActionModalState::new(action_kind, parameter),
            changes,
            repo_files,
            diff_find,
            term: init.term,
            annotations: init.annotations,
            checkpoints: {
                let mut cp = checkpoints::CheckpointDrawerState::new(w, cx);
                cp.open = init.checkpoints_open;
                cp.entries = init.checkpoints_entries;
                cp.active_diff = init.checkpoints_active_diff;
                cp.compare_from = init.checkpoints_compare_from;
                cp
            },
            generated_files,
        }
    }

    /// 订阅当前仓库全部文件过滤输入框事件。
    fn subscribe_repo_files_search(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, |v, src, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change)
                && let Some(p) = &mut v.git
                && src == p.repo_files.search
            {
                p.repo_files.filter(cx);
                p.repo_files
                    .list_scroll
                    .scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        })
    }

    /// 当前检出是否正在后台执行 AI 提交说明生成。
    pub(super) fn is_ai_generating_for(&self, co: &CheckoutIdentity) -> bool {
        matches!(
            self.commit_hub.jobs.get(&co.git_dir),
            Some(AiCommitJobState::Running { .. })
        )
    }

    /// 当前检出是否已有在后台生成完毕、待切回自动回填的 AI 提交说明。
    pub(super) fn has_ready_ai_commit_for(&self, co: &CheckoutIdentity) -> bool {
        matches!(
            self.commit_hub.jobs.get(&co.git_dir),
            Some(AiCommitJobState::Ready { .. })
        )
    }

    /// 返回当前正在后台运行中的 AI 提交说明状态文案（供顶部状态胶囊展示）。
    pub(super) fn running_ai_commit_label(&self) -> Option<String> {
        format_running_ai_commit_label(&self.commit_hub.jobs)
    }

    /// 将当前提交框草稿按 `git_dir` 持久化到工作区内存缓存，避免切仓或刷新丢失。
    fn save_commit_draft(
        &mut self,
        co: &CheckoutIdentity,
        msg: &Entity<TextareaState>,
        amend: bool,
        cx: &App,
    ) {
        let text = msg.read(cx).value().to_string();
        if text.is_empty() && !amend {
            self.commit_hub.drafts.remove(&co.git_dir);
        } else {
            self.commit_hub
                .drafts
                .insert(co.git_dir.clone(), (text, amend));
        }
    }

    /// 读取指定检出当前在途的 AI 流式预览文本（若无或为空则返回 `None`）。
    pub(super) fn ai_stream_preview_for(&self, co: &CheckoutIdentity) -> Option<String> {
        match self.commit_hub.jobs.get(&co.git_dir) {
            Some(AiCommitJobState::Running { stream_preview, .. }) => {
                let raw = stream_preview.lock().ok()?.clone();
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        }
    }

    /// 主动取消指定检出当前正在运行的 AI 提交说明生成任务。
    pub(super) fn cancel_commit_message_job(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self
            .git
            .as_ref()
            .map(|p| p.snapshot.checkout.git_dir.clone())
        else {
            return;
        };
        if let Some(AiCommitJobState::Running { cancel, .. }) = self.commit_hub.jobs.remove(&key) {
            cancel.cancel();
            self.receipt = Some("已停止 AI 生成提交说明".into());
            cx.notify();
        }
    }

    /// 返回指定检出的提交前 Diff 风险自检状态。
    pub(super) fn risk_job_for(&self, co: &CheckoutIdentity) -> Option<&RiskCheckJobState> {
        self.commit_hub.risk_jobs.get(&co.git_dir)
    }

    /// 主动取消指定检出当前正在运行的提交前 AI 自检任务。
    pub(super) fn cancel_risk_check_job(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self
            .git
            .as_ref()
            .map(|p| p.snapshot.checkout.git_dir.clone())
        else {
            return;
        };
        if let Some(RiskCheckJobState::Running { cancel, .. }) =
            self.commit_hub.risk_jobs.remove(&key)
        {
            cancel.cancel();
            self.receipt = Some("已停止提交前 AI 自检".into());
            cx.notify();
        }
    }

    /// 切回检出时优先回填后台已完成的 AI 提交说明，其次恢复之前保存的草稿。
    fn restore_or_apply_commit_draft(
        &mut self,
        co: &CheckoutIdentity,
        msg: &Entity<TextareaState>,
        amend: &mut bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cloned_state = match self.commit_hub.jobs.get(&co.git_dir) {
            Some(AiCommitJobState::Ready {
                agent_name,
                message,
            }) => Some(Ok((agent_name.clone(), message.clone()))),
            Some(AiCommitJobState::Failed(err)) => Some(Err(err.clone())),
            Some(AiCommitJobState::Running { .. }) | None => None,
        };
        match cloned_state {
            Some(Ok((agent_name, message))) => {
                self.commit_hub.jobs.remove(&co.git_dir);
                let saved_amend = self
                    .commit_hub
                    .drafts
                    .get(&co.git_dir)
                    .map_or(*amend, |(_, a)| *a);
                *amend = saved_amend;
                msg.update(cx, |s, cx| s.set_value(message.clone(), w, cx));
                self.commit_hub
                    .drafts
                    .insert(co.git_dir.clone(), (message, saved_amend));
                self.receipt = Some(format!("已回填 {agent_name} 生成的提交说明"));
                self.error = None;
                return;
            }
            Some(Err(err)) => {
                self.commit_hub.jobs.remove(&co.git_dir);
                self.error = Some(format!("AI 生成失败 · {err}"));
            }
            None => {}
        }
        if msg.read(cx).value().is_empty()
            && let Some((draft, saved_amend)) = self.commit_hub.drafts.get(&co.git_dir).cloned()
        {
            msg.update(cx, |s, cx| s.set_value(draft, w, cx));
            *amend = saved_amend;
        }
    }

    /// 切到已有缓存的仓库页签时零延迟显示，并在后台静默核验最新引用与状态。
    fn switch_git_tab(&mut self, query: Query, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.git
            && let Some(pos) = page.inactive.iter().position(|t| {
                Self::same_checkout(&t.query.checkout, &query.checkout) && t.cached.is_some()
            })
        {
            let target = page.inactive.remove(pos);
            if let Some(cached) = target.cached {
                let mut tabs = std::mem::take(&mut page.tabs);
                let mut inactive = std::mem::take(&mut page.inactive);
                let mut collapsed_tab_groups = std::mem::take(&mut page.collapsed_tab_groups);
                let old_page = self.git.take();
                if let Some(old) = old_page {
                    self.save_commit_draft(
                        &old.query.checkout,
                        &old.commit_msg,
                        old.commit_amend,
                        cx,
                    );
                    inactive.push(old.save_tab());
                }
                // 限制后台缓存的仓库快照数量，防止长会话内存无限增长。
                let excess = inactive.len().saturating_sub(MAX_CACHED_REPO_TABS);
                for slot in inactive.iter_mut().take(excess) {
                    slot.cached = None;
                }
                let board = self.board.as_ref();
                let target_head = Some(&cached.snapshot.head);
                let req_of = |co: &CheckoutIdentity| -> Option<String> {
                    let head = if co == &query.checkout {
                        target_head
                    } else {
                        inactive
                            .iter()
                            .find(|t| &t.query.checkout == co)
                            .and_then(|t| t.cached.as_ref())
                            .map(|c| &c.snapshot.head)
                    };
                    resolve_req_for_checkout(board, co, head).map(|(id, _)| id)
                };
                if let Some(req_id) = req_of(&query.checkout) {
                    collapsed_tab_groups.remove(&req_id);
                }
                if !tabs
                    .iter()
                    .any(|co| Self::same_checkout(co, &query.checkout))
                {
                    insert_tab_grouped(&mut tabs, query.checkout.clone(), req_of);
                }
                let badges = cached.badges;
                let commit_msg = cx.new(|cx| {
                    TextareaState::new(w, cx)
                        .rows(5)
                        .placeholder("输入提交说明（首行为标题，空一行后可写多行正文）")
                });
                let pending_bg = self.pending_bg_run.take();
                let active_bg_run = pending_bg
                    .filter(|id| self.bg_run_by_id(*id).is_some())
                    .or_else(|| self.latest_bg_for_checkout(&query.checkout).map(|r| r.id));
                let term_open = pending_bg.is_some()
                    || active_bg_run
                        .and_then(|id| self.bg_run_by_id(id))
                        .is_some_and(|r| r.is_running());
                let restored_query = target.query.clone();
                let mut next = self.assemble_git_page(
                    GitPageInit {
                        query: restored_query.clone(),
                        tabs,
                        inactive,
                        collapsed_tab_groups,
                        snapshot: cached.snapshot,
                        status: cached.status,
                        tree: cached.tree,
                        action_records: cached.action_records,
                        nav: target.nav,
                        layout: target.layout,
                        badges,
                        authors: cached.authors,
                        max_lane: cached.max_lane,
                        author: target.author,
                        compare_base: target.compare_base,
                        file_tree_mode: self.ui_state.git_file_tree,
                        graph: cached.graph,
                        graph_state: cached.graph_state,
                        mode: cached.mode,
                        search: target.search,
                        detail: cached.detail,
                        scroll: target.scroll,
                        files_scroll: target.files_scroll,
                        patch_scroll: target.patch_scroll,
                        focused_ref_key: target.focused_ref_key,
                        commit_msg,
                        commit_amend: false,
                        changes_filter: target.changes_filter,
                        changes_folded_dirs: target.changes_folded_dirs,
                        review_options: target.review_options,
                        staged_folded: target.staged_folded,
                        unstaged_folded: target.unstaged_folded,
                        generated_folded: target.generated_folded,
                        changes_scroll: target.changes_scroll,
                        repo_files_search: Some(target.repo_files_search),
                        repo_files_folded: target.repo_files_folded,
                        repo_files_selected: target.repo_files_selected,
                        repo_files_list_scroll: target.repo_files_list_scroll,
                        repo_files_preview_scroll: target.repo_files_preview_scroll,
                        repo_files_all: cached.repo_files_all,
                        repo_files_loaded_oid: cached.repo_files_loaded_oid,
                        repo_files_loaded: cached.repo_files_loaded,
                        repo_files_preview: cached.repo_files_preview,
                        repo_files_preview_lines: cached.repo_files_preview_lines,
                        file_history: target.file_history,
                        diff_find_input: Some(target.diff_find_input),
                        diff_find_open: target.diff_find_open,
                        term: TermDrawerState {
                            open: term_open,
                            expanded: target.term_expanded,
                            active_bg_run,
                            history: target.term_history,
                        },
                        selected_req_id: target.selected_req_id,
                        annotations: target.annotations,
                        checkpoints_open: target.checkpoints_open,
                        checkpoints_entries: target.checkpoints_entries,
                        checkpoints_active_diff: target.checkpoints_active_diff,
                        checkpoints_compare_from: target.checkpoints_compare_from,
                        quick_cmds: cached.quick_cmds,
                    },
                    w,
                    cx,
                );
                self.restore_or_apply_commit_draft(
                    &next.query.checkout,
                    &next.commit_msg,
                    &mut next.commit_amend,
                    w,
                    cx,
                );
                next.filter(cx);
                let snap_for_bus = next.snapshot.clone();
                let status_for_bus = next.status.clone();
                self.git = Some(next);
                self.publish_git_projection(&snap_for_bus, &status_for_bus);
                self.persist_ui_state(cx);
                self.set_active_view(PrimaryView::Git, cx);
                let pending_mode = if self
                    .pending_initial_mode
                    .as_ref()
                    .is_some_and(|(co, _)| Self::same_checkout(co, &query.checkout))
                {
                    self.pending_initial_mode.take().map(|(_, m)| m)
                } else {
                    None
                };
                if let Some(mode) = pending_mode {
                    self.switch_git_mode(mode, w, cx);
                }
                if pending_mode != Some(GitMode::Changes)
                    && self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                {
                    self.refresh_changes_context(w, cx);
                }
                cx.notify();
                self.open_git_with_silence(restored_query.for_refresh(), true, w, cx);
                return;
            }
        }
        self.open_git(query.for_refresh(), w, cx);
    }

    /// 订阅变更文件过滤框。
    fn subscribe_changes_filter(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, |v, src, event: &InputEvent, cx| {
            if let Some(p) = &mut v.git
                && src == p.changes.filter
                && matches!(event, InputEvent::Change)
            {
                p.changes.reset_selection();
                cx.notify();
            }
        })
    }

    /// 订阅差异页内搜索框（实时匹配、回车跳下一处、`Shift+Enter` 跳上一处）。
    fn subscribe_diff_find(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, |v, src, event: &InputEvent, cx| {
            let is_match = v.git.as_ref().is_some_and(|p| src == p.diff_find.input);
            if !is_match {
                return;
            }
            match event {
                InputEvent::Change => {
                    if let Some(p) = &mut v.git {
                        p.recompute_diff_find(cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { secondary, .. } => {
                    v.step_diff_find(!*secondary, cx);
                }
                _ => {}
            }
        })
    }

    /// 打开并聚焦差异页内搜索条。
    pub(super) fn open_diff_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.diff_find.open = true;
            p.recompute_diff_find(cx);
            let input = p.diff_find.input.clone();
            input.update(cx, |s, cx| s.focus(w, cx));
            cx.notify();
        }
    }

    /// 关闭差异页内搜索条并恢复焦点。
    pub(super) fn close_diff_find(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let was_open = self.git.as_ref().is_some_and(|p| p.diff_find.open);
        if !was_open {
            return false;
        }
        if let Some(p) = &mut self.git {
            p.diff_find.close();
        }
        w.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// 在差异页内搜索命中项间循环跳转，必要时自动展开所在折叠区间并居中滚动。
    pub(super) fn step_diff_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let count = p.diff_find.matches.len();
        if count == 0 {
            return;
        }
        p.diff_find.cursor = (p.diff_find.cursor + if forward { 1 } else { count - 1 }) % count;
        if let Some(line_idx) = p.diff_find.matches.get(p.diff_find.cursor).map(|(i, _)| *i)
            && let Some(row_idx) = p.detail.patch.reveal_and_row_for_line_idx(line_idx)
        {
            p.patch_scroll
                .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// 根据检出路径和分支名匹配已加载需求文档库中的对应需求及分工仓。
    pub(super) fn find_linked_requirement(
        &self,
        co: &CheckoutIdentity,
        head: &gitspace_domain::Head,
    ) -> Option<(String, String, Option<String>, Option<String>)> {
        let branch = match head {
            gitspace_domain::Head::Branch(b) => b.as_str(),
            gitspace_domain::Head::Detached(_) => "",
        };
        let path_str = co.relative_path.display().to_string();
        if let Some(b) = &self.board {
            for page in b.pages() {
                let id = &page.document.key.id;
                if branch.contains(id) || path_str.contains(id) {
                    let repo_rel = page.document.project.as_ref().and_then(|proj| {
                        proj.repositories
                            .iter()
                            .find(|r| {
                                path_str.ends_with(&r.repo)
                                    || co.relative_path.file_name().and_then(|s| s.to_str())
                                        == Some(r.repo.as_str())
                            })
                            .map(|r| r.repo.clone())
                            .or_else(|| proj.repositories.first().map(|r| r.repo.clone()))
                    });
                    return Some((
                        id.clone(),
                        page.document.title.clone(),
                        repo_rel,
                        page.document.state.clone(),
                    ));
                }
            }
        }
        // 未加载需求库或尚无文档时，复用工作树通用需求编号提取规则。
        if let Some((id, title)) = super::work::extract_req_from_worktree(branch, &co.relative_path)
        {
            return Some((id, title, None, None));
        }
        None
    }

    /// 切换 Git 顶层模式（提交历史 / 工作区变更 / 仓库文件）。
    pub(in crate::preview) fn switch_git_mode(
        &mut self,
        target: GitMode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            GitMode::Changes => {
                self.refresh_changes_context(w, cx);
                self.git_detail(None, 0, w, cx);
                // 切入「工作区变更」后仅轻量重扫工作区状态，避免重扫全仓历史提交与引用树。
                self.refresh_active_status_background(w, cx);
            }
            GitMode::History => {
                if let Some(i) = self.git.as_ref().and_then(|p| p.visible.first().copied()) {
                    self.git_detail(Some(i), 0, w, cx);
                } else if let Some(p) = &mut self.git {
                    p.mode = GitMode::History;
                    p.detail = Details::default();
                    cx.notify();
                }
            }
            GitMode::Files => self.load_repo_files(w, cx),
        }
    }

    /// 轻量后台刷新当前激活检出的工作区与暂存区状态（不重扫提交历史）。
    pub(super) fn refresh_active_status_background(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab_active || self.git_busy() || w.has_active_dialog(cx) {
            return;
        }
        let Some(checkout) = self.git.as_ref().map(|p| p.query.checkout.clone()) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!("status:{}", checkout.git_dir.display()));
        self.watch.last_git_auto_refresh = Some(std::time::Instant::now());
        self.run_read(
            Lane::GitStatus,
            "刷新变更状态",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let status = reader.checkout_status(&checkout)?;
                Ok(Response::StatusRefreshed {
                    checkout,
                    status,
                    message: String::new(),
                    affected_path: None,
                    was_staged: None,
                }
                .outcome())
            },
        );
    }

    /// 静默刷新当前激活 Git 检出，保留未提交草稿、筛选条件与当前所处模式。
    pub(super) fn refresh_active_git_background(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.tab_active || self.git_busy() || w.has_active_dialog(cx) {
            return;
        }
        let Some(q) = self.git.as_ref().map(|p| p.query.for_refresh()) else {
            return;
        };
        self.watch.last_git_auto_refresh = Some(std::time::Instant::now());
        self.open_git_with_silence(q, true, w, cx);
    }

    /// 使匹配提示（或全部）的后台非激活 Git 页签缓存失效，确保切换回去时拉取最新实况。
    /// 不可变提交对象缓存（`GitCache`）以 `RepoKey` + 完整对象号寻址，无需随工作区刷新清空。
    pub(super) fn invalidate_inactive_git_tabs(&mut self, repo_hint: Option<&str>) {
        let Some(p) = &mut self.git else {
            return;
        };
        for slot in &mut p.inactive {
            let matched = match repo_hint {
                None => true,
                Some(hint) => checkout_matches_hint(&slot.query.checkout, hint),
            };
            if matched {
                slot.cached = None;
            }
        }
    }

    /// 订阅当前 Git 页的历史搜索输入框事件。输入变动时取消进行中的内容搜索。
    fn subscribe_git_search(
        &self,
        search: &Entity<InputState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(search, w, |v, src, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. })
                && v.git.as_ref().is_some_and(|p| src == &p.search)
            {
                v.search_loaded(w, cx);
                return;
            }
            if let Some(p) = &mut v.git
                && src == &p.search
                && matches!(e, InputEvent::Change)
            {
                v.tasks.cancel_lane(Lane::GitSearch);
                if p.mode != GitMode::History && !src.read(cx).value().is_empty() {
                    p.mode = GitMode::History;
                    p.detail = Details::default();
                }
                p.found = None;
                p.full_search = None;
                p.filter(cx);
                p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify()
            }
        })
    }

    /// 判断两个检出身份是否指向同一物理检出位置（支持主仓与同一工作树路径归一化比对）。
    pub(super) fn same_checkout(a: &CheckoutIdentity, b: &CheckoutIdentity) -> bool {
        if a.repo != b.repo {
            return false;
        }
        a.git_dir == b.git_dir
            || (a.git_dir == a.repo.common.path && b.git_dir == b.repo.common.path)
            || a.relative_path == b.relative_path
    }

    /// 打开或切换检出（按 `git_reuse_tab` 设置决定复用已有同检出页签还是新开）。
    pub(super) fn open_or_switch_git(
        &mut self,
        query: Query,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ui_state.git_reuse_tab
            && let Some(p) = &self.git
        {
            if Self::same_checkout(&p.query.checkout, &query.checkout) {
                self.set_active_view(PrimaryView::Git, cx);
                let pending_mode = if self
                    .pending_initial_mode
                    .as_ref()
                    .is_some_and(|(co, _)| Self::same_checkout(co, &query.checkout))
                {
                    self.pending_initial_mode.take().map(|(_, m)| m)
                } else {
                    None
                };
                if let Some(mode) = pending_mode {
                    self.switch_git_mode(mode, w, cx);
                }
                if pending_mode != Some(GitMode::Changes)
                    && self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                {
                    self.refresh_changes_context(w, cx);
                }
                if let Some(bg_id) = self.pending_bg_run.take() {
                    let focus = self
                        .bg_run_by_id(bg_id)
                        .map(|r| r.terminal.read(cx).focus_handle());
                    if let Some(p) = &mut self.git {
                        p.term.active_bg_run = Some(bg_id);
                        p.term.open = true;
                    }
                    if let Some(fh) = focus {
                        w.focus(&fh, cx);
                    }
                } else {
                    self.focus_if_active(w, cx);
                }
                cx.notify();
                return;
            }
            if let Some(existing) = p
                .tabs
                .iter()
                .find(|co| Self::same_checkout(co, &query.checkout))
                .cloned()
            {
                let target_q = p
                    .inactive
                    .iter()
                    .find(|t| Self::same_checkout(&t.query.checkout, &existing))
                    .map(|t| t.query.clone())
                    .unwrap_or_else(|| self.query_for_checkout(existing));
                self.switch_git_tab(target_q, w, cx);
                return;
            }
        }
        if !self.ui_state.git_reuse_tab
            && let Some(p) = &mut self.git
        {
            p.inactive
                .retain(|t| !Self::same_checkout(&t.query.checkout, &query.checkout));
        }
        self.open_git(query, w, cx);
    }

    /// 切仓、切换引用、刷新使用分阶段读取：先载入引用与提交图，再按需异步加载文件清单与单文件差异。
    pub(super) fn open_git(&mut self, query: Query, w: &mut Window, cx: &mut Context<Self>) {
        self.open_git_with_silence(query, false, w, cx);
    }

    /// 打开或刷新 Git 视图；`silent == true` 时在后台更新快照而不抢占当前主视图焦点。
    fn open_git_with_silence(
        &mut self,
        query: Query,
        silent: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_switch_view() {
            return;
        }
        let catalog = self.session.catalog.clone();
        let query_id = query.filter_identity();
        let prev = self.git.as_ref().and_then(|p| {
            if p.query.checkout == query.checkout {
                (p.query.filter_identity() == query_id
                    || p.mode == GitMode::Changes && query_id.1.is_empty())
                .then(|| p.location())
            } else {
                p.inactive
                    .iter()
                    .find(|t| {
                        t.query.checkout == query.checkout && t.query.filter_identity() == query_id
                    })
                    .map(|t| t.location.clone())
            }
        });
        let dedup = Some(format!(
            "{}:{}:{}",
            query.checkout.git_dir.display(),
            query.dedup_anchor_key(),
            query.limit
        ));
        let same_silent_checkout = silent
            && self
                .git
                .as_ref()
                .is_some_and(|p| Self::same_checkout(&p.query.checkout, &query.checkout));
        self.tasks.cancel_lane(Lane::GitPageMore);
        self.tasks.cancel_lane(Lane::GitCommit);
        // 后台静默重扫同一检出时保留在途的 Diff/Blame 读取，避免切入变更视图首帧把刚发起的 Diff 误杀。
        if !same_silent_checkout {
            self.tasks.cancel_lane(Lane::GitDiff);
            self.tasks.cancel_lane(Lane::GitBlame);
        }
        self.tasks.cancel_lane(Lane::GitSearch);
        let ref_prefs = self.ui_state.clone();
        let ws_key = self.workspace_key();
        self.run_read(
            Lane::GitRepo,
            "读取本地 Git",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let mut query = query;
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog, cancel);
                query.resolve(&reader)?;
                let h = reader.history_tips(&query.checkout, &query.tips(), query.limit)?;
                query.validate(&h)?;
                Ok(assemble_loaded_response(
                    &db,
                    &reader,
                    query,
                    Arc::new(h),
                    prev,
                    ws_key,
                    &ref_prefs,
                    silent,
                    None,
                )?
                .outcome())
            },
        );
    }

    /// 增量分页加载下一批拓扑提交，仅对新增提交续算泳道，避免全量重算与覆盖最新状态。
    pub(super) fn load_more_commits(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        if !p.snapshot.has_more
            || p.snapshot.commits.len() >= 10_000
            || self.tasks.is_loading(Lane::GitRepo)
        {
            return;
        }
        p.page_error = None;
        let h = p.snapshot.clone();
        let checkout = p.query.checkout.clone();
        let anchors = p.query.anchors.clone();
        let excluded_ref_names = p.query.excluded_ref_names.clone();
        let mut graph_state = p.graph_state.clone();
        let tips = p.query.tips();
        let skip = h.commits.len();
        let page_size = self.default_page_size();
        let step = page_size.min(10_000usize.saturating_sub(skip));
        if step == 0 {
            return;
        }
        let dedup = Some(format!(
            "more:{}:{}:{skip}",
            checkout.git_dir.display(),
            anchors_key(&anchors)
        ));
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitPageMore,
            "加载更多提交",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                match reader.history_page(&h, &tips, skip, step) {
                    Ok((more, has_more)) => {
                        let seen: BTreeSet<&Oid> = h.commits.iter().map(|c| &c.oid).collect();
                        let new_commits: Vec<Commit> = more
                            .into_iter()
                            .filter(|c| !seen.contains(&c.oid))
                            .collect();
                        let more_lanes = graph_state.push_commits(&new_commits);
                        let max_lane = graph_state.max_lane();
                        Ok(Response::MoreCommits {
                            checkout,
                            anchors,
                            excluded_ref_names,
                            new_commits,
                            more_lanes,
                            has_more,
                            graph_state,
                            max_lane,
                        }
                        .outcome())
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(e),
                    Err(e) => Ok(Response::MoreError {
                        checkout,
                        anchors,
                        error: e.to_string(),
                    }
                    .outcome()),
                }
            },
        );
    }

    /// 将提交图、增量页、文件清单与单文件差异分别按原身份合入，避免异步响应串错对象。
    pub(super) fn show_git(&mut self, response: Response, w: &mut Window, cx: &mut Context<Self>) {
        match response {
            Response::Choices(items) => self.show_choices(items, w, cx),
            Response::RestoredTabs { tabs, active } => {
                self.pending_restored_tabs = tabs;
                self.open_git(self.query_for_checkout(active), w, cx);
            }
            Response::Loaded {
                query,
                snapshot,
                graph,
                graph_state,
                tree,
                action_records,
                authors,
                max_lane,
                location,
                annotations,
                managed_review,
                silent,
                locate,
            } => {
                let query = *query;
                let unchanged_silent = silent
                    && self.git.as_ref().is_some_and(|p| {
                        Self::same_checkout(&p.query.checkout, &query.checkout)
                            && p.snapshot.oid == snapshot.oid
                            && p.snapshot.refs == snapshot.refs
                            && p.status == snapshot.status
                            && p.snapshot.commits.len() <= snapshot.commits.len()
                    });
                if unchanged_silent {
                    if let Some(p) = &mut self.git {
                        let new_badges = GitPage::build_badges(&snapshot, &query.anchors);
                        p.query = query;
                        p.tree = tree;
                        p.tree_version = p.tree_version.wrapping_add(1);
                        p.action_records = action_records;
                        p.nav.filter(&p.tree, cx);
                        p.badges = new_badges;
                        p.annotations.saved = annotations.clone();
                        p.annotations.items = annotations;
                        match managed_review {
                            Some((req_id, notes)) => {
                                p.annotations.managed_req_id = Some(req_id);
                                p.annotations.req_review_notes = notes;
                            }
                            None => {
                                p.annotations.managed_req_id = None;
                                p.annotations.req_review_notes.clear();
                            }
                        }
                        if snapshot.commits.len() > p.snapshot.commits.len() {
                            p.snapshot = snapshot;
                            p.graph = graph;
                            p.graph_state = graph_state;
                            p.authors = authors;
                            p.max_lane = max_lane;
                            p.filter(cx);
                        }
                        let snap_for_bus = p.snapshot.clone();
                        let status_for_bus = p.status.clone();
                        self.publish_git_projection(&snap_for_bus, &status_for_bus);
                    }
                    if self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                    {
                        self.reload_git_quick_commands(cx);
                        // 兜底保护：若当前选中行仍无 Diff 内容且没有在途读取任务，立即补载。
                        if let Some(row) = self.git.as_ref().and_then(|p| {
                            p.detail
                                .patch
                                .is_unloaded()
                                .then_some(p.detail.row)
                                .flatten()
                        }) && !self.tasks.is_lane_active(Lane::GitDiff)
                        {
                            self.load_patch(row, ConflictView::default(), w, cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                struct PreservedCheckoutUi {
                    mode: GitMode,
                    location: Location,
                    commit_msg: Entity<TextareaState>,
                    commit_amend: bool,
                    changes_filter: Entity<InputState>,
                    changes_folded_dirs: BTreeSet<String>,
                    review_options: ReviewOptions,
                    staged_folded: bool,
                    unstaged_folded: bool,
                    generated_folded: bool,
                    changes_scroll: UniformListScrollHandle,
                    files_scroll: UniformListScrollHandle,
                    patch_scroll: UniformListScrollHandle,
                    focused_ref_key: Option<String>,
                    repo_files_search: Entity<InputState>,
                    repo_files_folded: BTreeSet<String>,
                    repo_files_selected: Option<PathBuf>,
                    repo_files_list_scroll: UniformListScrollHandle,
                    repo_files_preview_scroll: UniformListScrollHandle,
                    repo_files_all: Arc<Vec<PathBuf>>,
                    repo_files_loaded_oid: Option<Oid>,
                    repo_files_loaded: bool,
                    repo_files_preview: Option<gitspace_workspace::RepoFilePreview>,
                    repo_files_preview_lines: Arc<Vec<String>>,
                    file_history: Option<FileHistoryState>,
                    diff_find_input: Entity<InputState>,
                    diff_find_open: bool,
                    selected_req_id: Option<String>,
                    annotations_open: bool,
                    annotations_scope_all: bool,
                    checkpoints_open: bool,
                    checkpoints_entries: Vec<gitspace_domain::checkpoints::CheckpointEntry>,
                    checkpoints_active_diff: Option<checkpoints::ActiveCheckpointDiff>,
                    checkpoints_compare_from: Option<gitspace_application::review::Uuid>,
                    quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
                }
                let (mut tabs, mut inactive, mut collapsed_tab_groups) =
                    (vec![], vec![], BTreeSet::new());
                let mut prev_term = None;
                let mut prev_live: Option<PreservedCheckoutUi> = None;
                if let Some(mut page) = self
                    .git
                    .take()
                    .filter(|p| p.query.checkout.repo.workspace == query.checkout.repo.workspace)
                {
                    if Self::same_checkout(&page.query.checkout, &query.checkout) {
                        let head_changed = page.snapshot.oid != snapshot.oid;
                        let (keep_msg, keep_amend) = if head_changed {
                            self.commit_hub.drafts.remove(&query.checkout.git_dir);
                            (
                                cx.new(|cx| {
                                    TextareaState::new(w, cx).rows(5).placeholder(
                                        "输入提交说明（首行为标题，空一行后可写多行正文）",
                                    )
                                }),
                                false,
                            )
                        } else {
                            (page.commit_msg.clone(), page.commit_amend)
                        };
                        prev_term = Some((
                            page.term.open,
                            page.term.active_bg_run,
                            std::mem::take(&mut page.term.history),
                        ));
                        let repo_files_same_oid = !head_changed;
                        prev_live = Some(PreservedCheckoutUi {
                            mode: page.mode,
                            location: page.location(),
                            commit_msg: keep_msg,
                            commit_amend: keep_amend,
                            changes_filter: page.changes.filter.clone(),
                            changes_folded_dirs: std::mem::take(&mut page.changes.folded_dirs),
                            review_options: page.changes.options,
                            staged_folded: page.changes.staged_folded,
                            unstaged_folded: page.changes.unstaged_folded,
                            generated_folded: page.changes.generated_folded,
                            changes_scroll: page.changes.scroll.clone(),
                            files_scroll: page.files_scroll.clone(),
                            patch_scroll: page.patch_scroll.clone(),
                            focused_ref_key: page.focused_ref_key.clone(),
                            repo_files_search: page.repo_files.search.clone(),
                            repo_files_folded: std::mem::take(&mut page.repo_files.folded),
                            repo_files_selected: page.repo_files.selected.clone(),
                            repo_files_list_scroll: page.repo_files.list_scroll.clone(),
                            repo_files_preview_scroll: page.repo_files.preview_scroll.clone(),
                            repo_files_all: if repo_files_same_oid {
                                page.repo_files.all.clone()
                            } else {
                                Arc::new(vec![])
                            },
                            repo_files_loaded_oid: if repo_files_same_oid {
                                page.repo_files.loaded_oid.clone()
                            } else {
                                None
                            },
                            repo_files_loaded: repo_files_same_oid && page.repo_files.loaded,
                            repo_files_preview: if repo_files_same_oid {
                                page.repo_files.preview.clone()
                            } else {
                                None
                            },
                            repo_files_preview_lines: if repo_files_same_oid {
                                page.repo_files.preview_lines.clone()
                            } else {
                                Arc::new(vec![])
                            },
                            file_history: page.file_history.clone(),
                            diff_find_input: page.diff_find.input.clone(),
                            diff_find_open: page.diff_find.open,
                            selected_req_id: page.selected_req_id.clone(),
                            annotations_open: page.annotations.open,
                            annotations_scope_all: page.annotations.scope_all,
                            checkpoints_open: page.checkpoints.open,
                            checkpoints_entries: std::mem::take(&mut page.checkpoints.entries),
                            checkpoints_active_diff: page.checkpoints.active_diff.take(),
                            checkpoints_compare_from: page.checkpoints.compare_from,
                            quick_cmds: std::mem::take(&mut page.quick_cmds),
                        });
                    } else {
                        self.save_commit_draft(
                            &page.query.checkout,
                            &page.commit_msg,
                            page.commit_amend,
                            cx,
                        );
                    }
                    tabs = std::mem::take(&mut page.tabs);
                    inactive = std::mem::take(&mut page.inactive);
                    collapsed_tab_groups = std::mem::take(&mut page.collapsed_tab_groups);
                    inactive.push(page.save_tab());
                }
                let excess = inactive.len().saturating_sub(MAX_CACHED_REPO_TABS);
                for slot in inactive.iter_mut().take(excess) {
                    slot.cached = None;
                }
                let board = self.board.as_ref();
                let incoming_head = Some(&snapshot.head);
                let req_of = |co: &CheckoutIdentity| -> Option<String> {
                    let head = if co == &query.checkout {
                        incoming_head
                    } else {
                        inactive
                            .iter()
                            .find(|t| &t.query.checkout == co)
                            .and_then(|t| t.cached.as_ref())
                            .map(|c| &c.snapshot.head)
                    };
                    resolve_req_for_checkout(board, co, head).map(|(id, _)| id)
                };
                for restored in std::mem::take(&mut self.pending_restored_tabs) {
                    if !tabs.iter().any(|co| Self::same_checkout(co, &restored)) {
                        insert_tab_grouped(&mut tabs, restored, req_of);
                    }
                }
                if let Some(req_id) = req_of(&query.checkout) {
                    collapsed_tab_groups.remove(&req_id);
                }
                if !tabs
                    .iter()
                    .any(|co| Self::same_checkout(co, &query.checkout))
                {
                    insert_tab_grouped(&mut tabs, query.checkout.clone(), req_of);
                }
                let old = inactive
                    .iter()
                    .position(|t| Self::same_checkout(&t.query.checkout, &query.checkout))
                    .map(|i| inactive.remove(i));
                let ui = self.ui_state.clone();
                let (search, scroll, mut nav, layout, author, compare_base, old_quick_cmds) =
                    if let Some(p) = old {
                        let scroll = if p.query.filter_identity() == query.filter_identity() {
                            p.scroll
                        } else {
                            UniformListScrollHandle::new()
                        };
                        let old_quick_cmds = p.cached.map(|c| c.quick_cmds).unwrap_or_default();
                        (
                            p.search,
                            scroll,
                            p.nav,
                            p.layout,
                            p.author,
                            p.compare_base,
                            old_quick_cmds,
                        )
                    } else {
                        let mut layout = Layout::new(cx);
                        layout.refs = ui.git_refs_visible;
                        layout.split = ui.git_split;
                        layout.wrap = ui.git_wrap.unwrap_or(true);
                        layout.full = ui.git_full.unwrap_or(false);
                        layout.bottom = ui.git_detail_bottom;
                        (
                            cx.new(|cx| {
                                InputState::new(w, cx).placeholder("搜索提交、作者、分支或提交号")
                            }),
                            UniformListScrollHandle::new(),
                            Navigator::new(&tree, w, cx),
                            layout,
                            None,
                            None,
                            vec![],
                        )
                    };
                nav.filter(&tree, cx);
                let badges = GitPage::build_badges(&snapshot, &query.anchors);
                let (
                    live_mode,
                    live_location,
                    commit_msg,
                    commit_amend,
                    changes_filter,
                    changes_folded_dirs,
                    review_options,
                    staged_folded,
                    unstaged_folded,
                    generated_folded,
                    changes_scroll,
                    files_scroll,
                    patch_scroll,
                    focused_ref_key,
                    repo_files_search,
                    repo_files_folded,
                    repo_files_selected,
                    repo_files_list_scroll,
                    repo_files_preview_scroll,
                    repo_files_all,
                    repo_files_loaded_oid,
                    repo_files_loaded,
                    repo_files_preview,
                    repo_files_preview_lines,
                    file_history,
                    diff_find_input,
                    diff_find_open,
                    selected_req_id,
                    annotations_open,
                    annotations_scope_all,
                    checkpoints_open,
                    checkpoints_entries,
                    checkpoints_active_diff,
                    checkpoints_compare_from,
                    quick_cmds,
                ) = if let Some(keep) = prev_live {
                    (
                        Some(keep.mode),
                        Some(keep.location),
                        keep.commit_msg,
                        keep.commit_amend,
                        keep.changes_filter,
                        keep.changes_folded_dirs,
                        keep.review_options,
                        keep.staged_folded,
                        keep.unstaged_folded,
                        keep.generated_folded,
                        keep.changes_scroll,
                        keep.files_scroll,
                        keep.patch_scroll,
                        keep.focused_ref_key,
                        Some(keep.repo_files_search),
                        keep.repo_files_folded,
                        keep.repo_files_selected,
                        keep.repo_files_list_scroll,
                        keep.repo_files_preview_scroll,
                        keep.repo_files_all,
                        keep.repo_files_loaded_oid,
                        keep.repo_files_loaded,
                        keep.repo_files_preview,
                        keep.repo_files_preview_lines,
                        keep.file_history,
                        Some(keep.diff_find_input),
                        keep.diff_find_open,
                        keep.selected_req_id,
                        keep.annotations_open,
                        keep.annotations_scope_all,
                        keep.checkpoints_open,
                        keep.checkpoints_entries,
                        keep.checkpoints_active_diff,
                        keep.checkpoints_compare_from,
                        keep.quick_cmds,
                    )
                } else {
                    (
                        None,
                        None,
                        cx.new(|cx| {
                            TextareaState::new(w, cx)
                                .rows(5)
                                .placeholder("输入提交说明（首行为标题，空一行后可写多行正文）")
                        }),
                        false,
                        cx.new(|cx| InputState::new(w, cx).placeholder("过滤变更文件…")),
                        BTreeSet::new(),
                        ReviewOptions::default(),
                        false,
                        false,
                        true,
                        UniformListScrollHandle::new(),
                        UniformListScrollHandle::new(),
                        UniformListScrollHandle::new(),
                        None,
                        None,
                        BTreeSet::new(),
                        None,
                        UniformListScrollHandle::new(),
                        UniformListScrollHandle::new(),
                        Arc::new(vec![]),
                        None,
                        false,
                        None,
                        Arc::new(vec![]),
                        None,
                        None,
                        false,
                        None,
                        false,
                        false,
                        false,
                        vec![],
                        None,
                        None,
                        old_quick_cmds,
                    )
                };
                let effective_loc = if silent {
                    live_location.or(location)
                } else {
                    location
                };
                let pending_mode = if self
                    .pending_initial_mode
                    .as_ref()
                    .is_some_and(|(co, _)| Self::same_checkout(co, &query.checkout))
                {
                    self.pending_initial_mode.take().map(|(_, m)| m)
                } else {
                    None
                };
                let mode = pending_mode
                    .or_else(|| {
                        if silent {
                            live_mode.or_else(|| effective_loc.as_ref().map(|p| p.mode))
                        } else {
                            effective_loc.as_ref().map(|p| p.mode)
                        }
                    })
                    .unwrap_or(GitMode::History);
                let selected_oid = effective_loc.as_ref().and_then(|p| p.commit.clone());
                let prev_parent = effective_loc.as_ref().map_or(0, |p| p.parent);
                let prev_file = effective_loc.and_then(|p| p.file);
                let commit_index = if mode == GitMode::History && !snapshot.commits.is_empty() {
                    Some(
                        selected_oid
                            .as_ref()
                            .and_then(|oid| snapshot.commits.iter().position(|c| c.oid == *oid))
                            .unwrap_or(0),
                    )
                } else {
                    None
                };
                let parent = if commit_index
                    .is_some_and(|i| Some(&snapshot.commits[i].oid) == selected_oid.as_ref())
                {
                    prev_parent
                } else {
                    0
                };
                let pending_bg = self.pending_bg_run.take();
                let (term_open, active_bg_run, term_history) =
                    if let Some(id) = pending_bg.filter(|id| self.bg_run_by_id(*id).is_some()) {
                        let (_, _, hist) = prev_term.unwrap_or((false, None, vec![]));
                        (true, Some(id), hist)
                    } else if let Some((open, active, hist)) = prev_term {
                        let resolved = active
                            .filter(|id| self.bg_run_by_id(*id).is_some())
                            .or_else(|| self.latest_bg_for_checkout(&query.checkout).map(|r| r.id));
                        (open, resolved, hist)
                    } else {
                        let resolved = self.latest_bg_for_checkout(&query.checkout).map(|r| r.id);
                        let open = resolved
                            .and_then(|id| self.bg_run_by_id(id))
                            .is_some_and(|r| r.is_running());
                        (open, resolved, vec![])
                    };
                let mut page = self.assemble_git_page(
                    GitPageInit {
                        query,
                        tabs,
                        inactive,
                        collapsed_tab_groups,
                        status: snapshot.status.clone(),
                        snapshot,
                        tree,
                        action_records,
                        nav,
                        layout,
                        badges,
                        authors,
                        max_lane,
                        author,
                        compare_base,
                        file_tree_mode: ui.git_file_tree,
                        graph,
                        graph_state,
                        mode,
                        search,
                        detail: Details::default(),
                        scroll,
                        files_scroll,
                        patch_scroll,
                        focused_ref_key,
                        commit_msg,
                        commit_amend,
                        changes_filter,
                        changes_folded_dirs,
                        review_options,
                        staged_folded,
                        unstaged_folded,
                        generated_folded,
                        changes_scroll,
                        repo_files_search,
                        repo_files_folded,
                        repo_files_selected,
                        repo_files_list_scroll,
                        repo_files_preview_scroll,
                        repo_files_all,
                        repo_files_loaded_oid,
                        repo_files_loaded,
                        repo_files_preview,
                        repo_files_preview_lines,
                        file_history,
                        diff_find_input,
                        diff_find_open,
                        term: TermDrawerState {
                            open: term_open,
                            expanded: false,
                            active_bg_run,
                            history: term_history,
                        },
                        selected_req_id,
                        annotations: {
                            let mut st = AnnotationPaneState::new(
                                annotations,
                                annotations_open,
                                annotations_scope_all,
                                w,
                                cx,
                            );
                            if let Some((req_id, notes)) = managed_review {
                                st.managed_req_id = Some(req_id);
                                st.req_review_notes = notes;
                            }
                            st
                        },
                        checkpoints_open,
                        checkpoints_entries,
                        checkpoints_active_diff,
                        checkpoints_compare_from,
                        quick_cmds,
                    },
                    w,
                    cx,
                );
                self.restore_or_apply_commit_draft(
                    &page.query.checkout,
                    &page.commit_msg,
                    &mut page.commit_amend,
                    w,
                    cx,
                );
                page.filter(cx);
                let mut cleared_filter = false;
                if let Some(hint) = locate.as_ref()
                    && hint.center_commit
                    && let Some(idx) = commit_index
                    && !page.visible.contains(&idx)
                {
                    if let Some(c) = page.snapshot.commits.get(idx)
                        && page.author.as_ref().is_some_and(|a| a != &c.author)
                    {
                        page.author = None;
                        cleared_filter = true;
                    }
                    if !page.search.read(cx).value().is_empty() {
                        page.search.update(cx, |s, cx| s.set_value("", w, cx));
                        cleared_filter = true;
                    }
                    if page.found.take().is_some() {
                        cleared_filter = true;
                    }
                    page.filter(cx);
                }
                let snap_for_bus = page.snapshot.clone();
                let status_for_bus = page.status.clone();
                self.git = Some(page);
                self.publish_git_projection(&snap_for_bus, &status_for_bus);
                if !silent {
                    self.set_active_view(PrimaryView::Git, cx);
                    self.focus_if_active(w, cx);
                }
                match mode {
                    GitMode::Changes => {
                        self.refresh_changes_context(w, cx);
                        self.git_detail_with_file(None, 0, prev_file, w, cx);
                    }
                    GitMode::History => {
                        if let Some(i) = commit_index {
                            self.git_detail_with_file(Some(i), parent, prev_file, w, cx);
                        }
                    }
                    GitMode::Files => self.load_repo_files(w, cx),
                }
                if let Some(hint) = locate {
                    if let Some(p) = &mut self.git {
                        p.focused_ref_key = hint.ref_key;
                        if hint.center_commit
                            && let Some(idx) = commit_index
                            && let Some(pos) = p.visible.iter().position(|i| *i == idx)
                        {
                            p.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                        }
                    }
                    if let Some(msg) = hint.receipt {
                        self.receipt = Some(if cleared_filter {
                            format!("{msg}（已清空提交筛选）")
                        } else {
                            msg
                        });
                    }
                    cx.notify();
                }
            }
            Response::LocateMissed(msg) => {
                self.receipt = Some(msg);
                cx.notify();
            }
            Response::MoreCommits {
                checkout,
                anchors,
                excluded_ref_names,
                new_commits,
                more_lanes,
                has_more,
                graph_state,
                max_lane,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.query.anchors == anchors
                    && p.query.excluded_ref_names == excluded_ref_names
                {
                    let snap = Arc::make_mut(&mut p.snapshot);
                    let existing: BTreeSet<Oid> =
                        snap.commits.iter().map(|c| c.oid.clone()).collect();
                    let mut appended = false;
                    for (commit, lane) in new_commits.into_iter().zip(more_lanes) {
                        if !existing.contains(&commit.oid) {
                            snap.commits.push(commit);
                            p.graph.push(lane);
                            appended = true;
                        }
                    }
                    snap.has_more = has_more && snap.commits.len() < 10_000;
                    p.graph_state = graph_state;
                    p.max_lane = max_lane;
                    p.query.limit = snap.commits.len();
                    if appended {
                        p.authors = compute_authors(&snap.commits);
                    }
                    p.page_error = None;
                    let snap_for_bus = p.snapshot.clone();
                    let status_for_bus = p.status.clone();
                    p.filter(cx);
                    self.publish_git_projection(&snap_for_bus, &status_for_bus);
                }
            }
            Response::MoreError {
                checkout,
                anchors,
                error,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.query.anchors == anchors
                {
                    p.page_error = Some(error);
                }
            }
            Response::CommitFiles {
                checkout,
                commit,
                commit_oid,
                parent,
                compare,
                restore_file,
                files,
                mode,
            } => {
                if let Some((left, right)) = &compare {
                    self.git_cache.insert_files(
                        FilesKey::Compare {
                            repo: checkout.repo.clone(),
                            left: left.clone(),
                            right: right.clone(),
                        },
                        files.clone(),
                    );
                } else if let Some(oid) = &commit_oid {
                    self.git_cache.insert_files(
                        FilesKey::Commit {
                            repo: checkout.repo.clone(),
                            oid: oid.clone(),
                            parent,
                        },
                        files.clone(),
                    );
                }
                let first_match = if let Some(p) = &mut self.git {
                    if p.query.checkout != checkout || p.detail.parent != parent {
                        return;
                    }
                    let same_commit = match (&compare, commit_oid.as_ref()) {
                        (Some(_), _) => p.detail.compare == compare,
                        (None, Some(oid)) => {
                            p.detail
                                .commit
                                .and_then(|i| p.snapshot.commits.get(i))
                                .map(|c| &c.oid)
                                == Some(oid)
                        }
                        (None, None) => mode == GitMode::Changes,
                    };
                    if !same_commit {
                        return;
                    }
                    p.mode = mode;
                    p.detail.commit = commit;
                    p.detail.parent = parent;
                    p.detail.compare = compare;
                    let selected_row = restore_file
                        .as_ref()
                        .and_then(|f| files.iter().position(|x| x == f))
                        .or_else(|| (!files.is_empty()).then_some(0));
                    p.detail.set_files((*files).clone());
                    p.detail.row = selected_row;
                    p.detail.patch = Patch::default();
                    if p.detail.row.is_none() {
                        p.layout.focus_diff = false;
                    }
                    p.files_scroll = UniformListScrollHandle::new();
                    p.patch_scroll = UniformListScrollHandle::new();
                    selected_row
                } else {
                    return;
                };
                if let Some(row) = first_match {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::Patch {
                checkout,
                change,
                row,
                patch,
                cacheable,
                working_stamp,
            } => {
                let ignore_ws = patch.ignore_ws;
                if cacheable {
                    self.git_cache.insert_patch(
                        &checkout,
                        &change,
                        ignore_ws,
                        (*patch).to_cached(),
                    );
                } else if let Some(stamp) = working_stamp {
                    self.git_cache.insert_working_patch(
                        &checkout,
                        &change,
                        ignore_ws,
                        stamp,
                        (*patch).to_cached(),
                    );
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.detail.row == Some(row)
                    && p.detail.files.get(row) == Some(&change)
                {
                    let tab_width = self.ui_state.git_tab_width;
                    let mut next = *patch;
                    next.apply_tab_width(tab_width);
                    p.detail.patch = next;
                    p.patch_scroll = UniformListScrollHandle::new();
                    p.recompute_diff_find(cx);
                    if let Some((target_fp, left, line_no)) = p.annotations.pending_jump.clone()
                        && target_fp == change.path.display().to_string()
                    {
                        p.annotations.pending_jump = None;
                        let show_sign =
                            diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style)
                                .show_sign();
                        let syntax_on = self.ui_state.git_syntax_highlight;
                        p.reflow(show_sign, syntax_on, tab_width, w, cx);
                        if let Some(row_idx) =
                            p.detail.patch.reveal_and_row_for_side_line(left, line_no)
                        {
                            p.patch_scroll
                                .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
                        }
                    }
                    p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    self.focus_if_active(w, cx);
                }
            }
            Response::Found(checkout, mode, term, ids) => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.search_request(cx) == Some((mode, term))
                {
                    p.found = Some(ids);
                    p.full_search = None;
                    p.filter(cx);
                    p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Response::FullSearchFound {
                checkout,
                mode,
                term,
                commits,
                truncated,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.full_search_request(cx) == Some((mode, term.clone()))
                {
                    p.full_search = Some(FullSearchState {
                        mode,
                        term,
                        commits,
                        truncated,
                        selected: None,
                    });
                    p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Response::Origins {
                checkout,
                file,
                oid,
                origins,
            } => {
                if let Some(id) = oid {
                    self.git_cache.insert_origins(
                        &checkout,
                        id,
                        file.path.clone(),
                        origins.clone(),
                    );
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.detail.row.and_then(|i| p.detail.files.get(i)) == Some(&file)
                {
                    p.detail.patch.show_origins((*origins).clone());
                    self.focus_if_active(w, cx);
                }
            }
            Response::RepoFileOrigins {
                checkout,
                path,
                oid,
                origins,
            } => {
                if let Some(id) = oid {
                    self.git_cache
                        .insert_origins(&checkout, id, path.clone(), origins.clone());
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.repo_files.selected.as_ref() == Some(&path)
                {
                    p.repo_files.origins = origins;
                    p.repo_files.annotate = true;
                }
            }
            Response::FileHistory {
                checkout,
                path,
                commits,
            } => {
                let first_ready = !commits.is_empty();
                let mut matched = false;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && let Some(fh) = &mut p.file_history
                    && fh.path == path
                {
                    fh.commits = commits;
                    fh.loading = false;
                    fh.selected = first_ready.then_some(0);
                    matched = true;
                }
                if matched && first_ready {
                    self.open_file_history_commit(0, w, cx);
                }
            }
            Response::FileHistoryFiles {
                checkout,
                files,
                target_path,
            } => {
                let selected_row = if files.is_empty() {
                    None
                } else if target_path.as_os_str().is_empty() {
                    Some(0)
                } else {
                    files.iter().position(|c| c.path == target_path).or(Some(0))
                };
                let mut matched = false;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && (p.file_history.is_some() || p.full_search.is_some())
                {
                    p.detail.set_files(files);
                    p.detail.row = selected_row;
                    p.detail.patch = Patch::default();
                    matched = true;
                }
                if matched && let Some(row) = selected_row {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::RepoFiles {
                checkout,
                oid,
                files,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    p.repo_files.all = files;
                    p.repo_files.loaded_oid = oid;
                    p.repo_files.loaded = true;
                    p.repo_files.filter(cx);
                    if let Some(sel) = p.repo_files.selected.clone() {
                        p.repo_files.scroll_to_file(&sel, p.file_tree_mode);
                    } else {
                        p.repo_files
                            .list_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                    }
                }
            }
            Response::RepoFilePreview {
                checkout,
                path,
                preview,
                syntax_cache,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.repo_files.selected.as_ref() == Some(&path)
                {
                    p.repo_files.set_preview(Some(preview));
                    p.repo_files.preview_syntax = syntax_cache;
                    p.repo_files.selection.clear();
                    let row = p
                        .annotations
                        .preview_jump
                        .take()
                        .filter(|(fp, _)| fp == &path)
                        .map_or(0, |(_, line)| {
                            line.saturating_sub(1)
                                .min(p.repo_files.preview_lines.len().saturating_sub(1))
                        });
                    p.repo_files.preview_scroll.scroll_to_item(
                        row,
                        if row == 0 {
                            ScrollStrategy::Top
                        } else {
                            ScrollStrategy::Center
                        },
                    );
                }
            }
            Response::CopiedText { text, receipt } => {
                self.copy_with_receipt(text, receipt, cx);
            }
            Response::WorktreeResolved(checkout) => {
                let q = self.query_for_checkout(checkout);
                self.open_or_switch_git(q, w, cx);
            }
            Response::WorktreeMigrated { checkout, message } => {
                self.receipt = Some(message);
                self.pending_initial_mode = Some((checkout.clone(), GitMode::Changes));
                let q = self.query_for_checkout(checkout);
                self.open_or_switch_git(q, w, cx);
            }
            Response::Impact(plan) => self.impact(*plan, w, cx),
            Response::StatusRefreshed {
                checkout,
                status,
                message,
                affected_path,
                was_staged,
            } => {
                if !message.is_empty() {
                    self.receipt = Some(message);
                }
                let mut reload_row = None;
                let mut snap_for_bus = None;
                let mut status_for_bus = None;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    let status_changed = p.status != status;
                    p.status = status;
                    snap_for_bus = Some(p.snapshot.clone());
                    status_for_bus = Some(p.status.clone());
                    if p.mode == GitMode::Changes && (status_changed || affected_path.is_some()) {
                        let prev_row = p.detail.row;
                        let prev_change = prev_row.and_then(|i| p.detail.files.get(i)).cloned();
                        let next_files = p.status.changes.clone();
                        p.detail.patch.gutter_selected.clear();
                        p.detail.patch.gutter_last_line = None;
                        p.detail.set_files(next_files);
                        p.changes.reset_selection();
                        // 暂存后按筛选后的相邻行继续审阅，不能跳回已排除的测试或其他隐藏文件。
                        let visible = p
                            .changes
                            .display_model(
                                &p.detail.files,
                                p.detail.files_version,
                                p.file_tree_mode,
                                &p.generated_files,
                                cx,
                            )
                            .visible_order
                            .clone();
                        if visible.is_empty() {
                            p.detail.row = None;
                            p.detail.patch = Patch::default();
                        } else if let Some(prev) = &prev_change
                            && let Some(idx) = visible
                                .iter()
                                .copied()
                                .find(|&i| &p.detail.files[i] == prev)
                        {
                            p.detail.row = Some(idx);
                            let should_reload = affected_path
                                .as_deref()
                                .is_none_or(|path| path == prev.path.as_path());
                            if should_reload {
                                reload_row = Some(idx);
                            }
                        } else {
                            let target_staged = prev_change
                                .as_ref()
                                .map(|c| c.side == Side::Index)
                                .or_else(|| was_staged.map(|s| !s));
                            let next = next_review_row(
                                &p.detail.files,
                                &visible,
                                prev_row.unwrap_or(0),
                                target_staged,
                                prev_change.as_ref(),
                            );
                            p.detail.row = next;
                            reload_row = next;
                        }
                    }
                    cx.notify();
                }
                if let (Some(snap), Some(st)) = (snap_for_bus, status_for_bus) {
                    let co_rel = checkout.relative_path.display().to_string();
                    self.watch.note_self_git_write(&co_rel);
                    if let Some(prof) = &self.session.profile {
                        for repo in &prof.repositories {
                            if repo.repo.common.path == checkout.repo.common.path {
                                self.watch
                                    .note_self_git_write(&repo.relative_path.display().to_string());
                            }
                        }
                    }
                    self.publish_git_projection(&snap, &st);
                }
                if let Some(row) = reload_row {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::Executed { checkout, result } => {
                let co_rel = checkout.relative_path.display().to_string();
                self.watch.note_self_git_write(&co_rel);
                if let Some(prof) = &self.session.profile {
                    for repo in &prof.repositories {
                        if repo.repo.common.path == checkout.repo.common.path {
                            self.watch
                                .note_self_git_write(&repo.relative_path.display().to_string());
                        }
                    }
                }
                if let Some(page) = &mut self.git {
                    if Self::same_checkout(&page.query.checkout, &checkout) {
                        let query = page.query.for_refresh();
                        self.open_git(query, w, cx);
                    } else {
                        for slot in &mut page.inactive {
                            if Self::same_checkout(&slot.query.checkout, &checkout) {
                                slot.cached = None;
                            }
                        }
                    }
                }
                match result {
                    Ok(msg) => {
                        self.receipt = Some(msg);
                        self.invalidate_ops_cache(w, cx);
                    }
                    Err(err) => self.error = Some(err),
                }
            }
            Response::ExecutedLoaded {
                checkout,
                message,
                loaded,
            } => {
                let same_active = self
                    .git
                    .as_ref()
                    .is_some_and(|page| Self::same_checkout(&page.query.checkout, &checkout));
                if same_active {
                    self.show_git(*loaded, w, cx);
                } else if let Some(page) = &mut self.git {
                    for slot in &mut page.inactive {
                        if Self::same_checkout(&slot.query.checkout, &checkout) {
                            slot.cached = None;
                        }
                    }
                }
                self.receipt = Some(message);
                self.invalidate_ops_cache(w, cx);
            }
            Response::AnnotationSynced {
                checkout,
                local_id,
                req_id,
                note_id,
            } => {
                let next_items = if let Some(p) = &mut self.git
                    && Self::same_checkout(&p.query.checkout, &checkout)
                {
                    if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == local_id) {
                        slot.linked_req_id = Some(req_id.clone());
                        slot.linked_note_id = Some(note_id);
                        slot.sync_state = gitspace_workspace::AnnotationSyncState::Synced;
                        slot.sync_error = None;
                    }
                    Some(p.annotations.items.clone())
                } else {
                    None
                };
                if let Some(items) = next_items
                    && self.persist_git_annotations(&items, cx)
                {
                    self.receipt = Some(format!("批注已同步至需求 {req_id} · review-notes.md"));
                }
            }
            Response::AnnotationSyncFailed {
                checkout,
                local_id,
                message,
                diverged,
            } => {
                let next_items = if let Some(p) = &mut self.git
                    && Self::same_checkout(&p.query.checkout, &checkout)
                {
                    if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == local_id) {
                        slot.sync_state = if diverged {
                            gitspace_workspace::AnnotationSyncState::Diverged
                        } else {
                            gitspace_workspace::AnnotationSyncState::Failed
                        };
                        slot.sync_error = Some(message.clone());
                    }
                    Some(p.annotations.items.clone())
                } else {
                    None
                };
                if let Some(items) = next_items {
                    let _ = self.persist_git_annotations(&items, cx);
                }
                self.receipt = Some(message);
            }
            Response::AnnotationSyncNotice { checkout, message } => {
                if self
                    .git
                    .as_ref()
                    .is_some_and(|p| Self::same_checkout(&p.query.checkout, &checkout))
                {
                    self.receipt = Some(message);
                }
            }
            Response::RebaseEditorLoaded {
                checkout,
                base,
                commits,
            } => {
                self.show_rebase_editor_dialog(checkout, base, commits, w, cx);
            }
            Response::StashPreviewLoaded {
                checkout,
                selector,
                changes,
            } => {
                self.show_stash_preview_dialog(checkout, selector, changes, w, cx);
            }
            Response::ConflictEditorLoaded {
                checkout,
                path,
                op_external,
                three_way,
            } => {
                self.show_conflict_editor_dialog(checkout, path, op_external, *three_way, w, cx);
            }
            resp @ (Response::CheckpointsLoaded { .. }
            | Response::CheckpointCreated { .. }
            | Response::CheckpointDiffLoaded { .. }) => {
                self.handle_checkpoint_response(resp, w, cx);
            }
        }
    }

    /// 路径与修改内容筛选需要显式回车。始终在后台处理且可随时取消。
    fn search_loaded(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some((mode, term)) = p.search_request(cx) else {
            return;
        };
        if term.is_empty() {
            return;
        }
        let h = p.snapshot.clone();
        let checkout = h.checkout.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "{}:{mode:?}:{term}:{}",
            h.checkout.git_dir.display(),
            h.commits.len()
        ));
        self.run_read(
            Lane::GitSearch,
            "搜索已载入提交的变更",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let matches = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .search_history(&h, mode, &term)?;
                Ok(Response::Found(checkout, mode, term, matches).outcome())
            },
        );
    }

    /// 突破当前已加载分页窗口，在全仓范围内按说明/作者/路径/内容执行只读检索（上限 500 条）。
    pub(super) fn search_full_history(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some((mode, term)) = p.full_search_request(cx) else {
            return;
        };
        let checkout = p.query.checkout.clone();
        let tips = p.query.tips();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "full-search:{}:{mode:?}:{term}",
            checkout.git_dir.display(),
        ));
        self.run_read(
            Lane::GitSearch,
            "检索全仓历史",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let (commits, truncated) = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .search_full_history(&checkout, &tips, mode, &term, 500)?;
                Ok(Response::FullSearchFound {
                    checkout,
                    mode,
                    term,
                    commits,
                    truncated,
                }
                .outcome())
            },
        );
    }

    /// 退出全仓历史检索结果，恢复分页拓扑视图。
    pub(super) fn clear_full_search(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.full_search = None;
            cx.notify();
        }
    }

    /// 在全仓历史检索结果中选中某笔提交并按需读取变更文件列表。
    pub(super) fn select_full_search_commit(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(fs) = &mut p.full_search else { return };
        let Some(target) = fs.commits.get(index).cloned() else {
            return;
        };
        fs.selected = Some(index);
        let checkout = p.query.checkout.clone();
        let snapshot_idx = p.snapshot.commits.iter().position(|c| c.oid == target.oid);
        if let Some(idx) = snapshot_idx {
            self.git_detail(Some(idx), 0, w, cx);
            return;
        }
        p.mode = GitMode::History;
        p.detail.commit = None;
        p.detail.parent = 0;
        p.detail.compare = None;
        p.detail.row = None;
        p.detail.patch = Patch::default();
        p.detail.clear_files();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let catalog = self.session.catalog.clone();
        let target_path = PathBuf::new();
        let dedup = Some(format!(
            "full-search-commit:{}:{}",
            checkout.git_dir.display(),
            target.oid.as_str()
        ));
        cx.notify();
        self.run_read(
            Lane::GitCommit,
            "读取检索提交的文件变更",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let files = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .commit_files_for(&checkout, &target, 0)?;
                Ok(Response::FileHistoryFiles {
                    checkout,
                    files,
                    target_path,
                }
                .outcome())
            },
        );
    }

    /// 比较选中的两个真实对象，沿用文件列表缓存与按需单文件差异加载。
    fn compare_git(&mut self, left: Oid, right: Oid, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let h = p.snapshot.clone();
        let checkout = h.checkout.clone();
        let index = h.commits.iter().position(|c| c.oid == right);
        p.mode = GitMode::History;
        p.detail.commit = index;
        p.detail.parent = 0;
        p.detail.compare = Some((left.clone(), right.clone()));
        p.detail.clear_files();
        p.detail.row = None;
        p.detail.patch = Patch::default();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let cache_key = FilesKey::Compare {
            repo: checkout.repo.clone(),
            left: left.clone(),
            right: right.clone(),
        };
        if let Some(files) = self.git_cache.get_files(&cache_key) {
            self.tasks.cancel_lane(Lane::GitCommit);
            self.show_git(
                Response::CommitFiles {
                    checkout,
                    commit: index,
                    commit_oid: Some(right.clone()),
                    parent: 0,
                    compare: Some((left, right)),
                    restore_file: None,
                    files,
                    mode: GitMode::History,
                },
                w,
                cx,
            );
            return;
        }
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "cmp:{}:{}..{}",
            checkout.git_dir.display(),
            left.as_str(),
            right.as_str()
        ));
        self.run_read(
            Lane::GitCommit,
            "比较两个版本",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let files = Arc::new(reader.compare_commits(&h, &left, &right)?);
                Ok(Response::CommitFiles {
                    checkout,
                    commit: index,
                    commit_oid: Some(right.clone()),
                    parent: 0,
                    compare: Some((left, right)),
                    restore_file: None,
                    files,
                    mode: GitMode::History,
                }
                .outcome())
            },
        );
    }

    /// 立即高亮所选提交并取消旧差异任务；先查不可变缓存，未命中再后台读取变更文件清单。
    fn git_detail(
        &mut self,
        commit: Option<usize>,
        parent: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.git_detail_with_file(commit, parent, None, w, cx);
    }

    /// 支持在重新加载后按原文件对象尝试恢复选中项。
    fn git_detail_with_file(
        &mut self,
        commit: Option<usize>,
        parent: usize,
        restore_file: Option<Change>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let h = p.snapshot.clone();
        let checkout = h.checkout.clone();
        let mode = if commit.is_some() {
            GitMode::History
        } else {
            GitMode::Changes
        };
        p.mode = mode;
        p.action_modal.close();
        if p.detail.commit != commit {
            p.commit_msg_expanded = false;
            p.focused_ref_key = None;
        }
        p.detail.commit = commit;
        p.detail.parent = parent;
        p.detail.compare = None;
        p.checkpoints.active_diff = None;
        p.detail.row = None;
        p.detail.patch = Patch::default();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let Some(idx) = commit else {
            // 变更模式直接复用状态快照，零 Git 调用，并取消陈旧的提交文件读取。
            self.tasks.cancel_lane(Lane::GitCommit);
            let files = p.status.changes.clone();
            let row = restore_file
                .as_ref()
                .and_then(|f| files.iter().position(|x| x == f))
                .or_else(|| (!files.is_empty()).then_some(0));
            p.detail.set_files(files);
            p.detail.row = row;
            p.files_scroll = UniformListScrollHandle::new();
            p.patch_scroll = UniformListScrollHandle::new();
            cx.notify();
            if let Some(r) = row {
                self.load_patch(r, ConflictView::default(), w, cx);
            }
            return;
        };
        let Some(target) = h.commits.get(idx).cloned() else {
            return;
        };
        let oid = target.oid.clone();
        let cache_key = FilesKey::Commit {
            repo: checkout.repo.clone(),
            oid: oid.clone(),
            parent,
        };
        if let Some(files) = self.git_cache.get_files(&cache_key) {
            self.tasks.cancel_lane(Lane::GitCommit);
            let row = restore_file
                .as_ref()
                .and_then(|f| files.iter().position(|x| x == f))
                .or_else(|| (!files.is_empty()).then_some(0));
            p.detail.set_files((*files).clone());
            p.detail.row = row;
            p.files_scroll = UniformListScrollHandle::new();
            p.patch_scroll = UniformListScrollHandle::new();
            if let Some(pos) = p.visible.iter().position(|i| *i == idx) {
                p.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            cx.notify();
            if let Some(r) = row {
                self.load_patch(r, ConflictView::default(), w, cx);
            }
            return;
        }
        p.detail.clear_files();
        if let Some(pos) = p.visible.iter().position(|i| *i == idx) {
            p.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
        }
        cx.notify();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "files:{}:{}:{parent}",
            checkout.git_dir.display(),
            oid.as_str()
        ));
        self.run_read(
            Lane::GitCommit,
            "读取变更文件",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let files = Arc::new(reader.changed(&checkout, &target, parent)?);
                Ok(Response::CommitFiles {
                    checkout,
                    commit: Some(idx),
                    commit_oid: Some(oid),
                    parent,
                    compare: None,
                    restore_file,
                    files,
                    mode: GitMode::History,
                }
                .outcome())
            },
        );
    }

    /// 点击具体文件只重新请求该文件的差异。
    fn git_patch(&mut self, row: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.load_patch(row, ConflictView::default(), w, cx);
    }

    /// 切换未合并文件的比较版本与普通文件共用可取消的 `GitDiff` 通道。
    fn load_patch(
        &mut self,
        row: usize,
        conflict: ConflictView,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(change) = p.detail.files.get(row).cloned() else {
            return;
        };
        let checkout = p.query.checkout.clone();
        let ignore_ws = p.layout.ignore_ws;
        let tab_width = self.ui_state.git_tab_width;
        let syntax_on = self.ui_state.git_syntax_highlight;
        p.detail.row = Some(row);
        p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.tasks.cancel_lane(Lane::GitBlame);
        let working_stamp = if p.checkpoints.active_diff.is_none()
            && matches!(change.side, Side::Working | Side::Index | Side::New)
        {
            let target_path = if matches!(change.side, Side::Index) {
                Some(checkout.git_dir.join("index"))
            } else {
                self.session.profile.as_ref().map(|pr| {
                    pr.workspace
                        .root
                        .path
                        .join(&checkout.relative_path)
                        .join(&change.path)
                })
            };
            target_path.and_then(|fp| {
                let m = fp.symlink_metadata().ok()?;
                let ns = m
                    .modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_nanos() as i128;
                Some((m.len(), ns))
            })
        } else {
            None
        };
        let cached_opt = if p.checkpoints.active_diff.is_none() {
            if matches!(change.side, Side::Commit { .. }) {
                self.git_cache.get_patch(&checkout, &change, ignore_ws)
            } else if let Some(stamp) = working_stamp {
                self.git_cache
                    .get_working_patch(&checkout, &change, ignore_ws, stamp)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(cached) = cached_opt {
            self.tasks.cancel_lane(Lane::GitDiff);
            let mut next = Patch::from_cached(cached);
            next.apply_tab_width(tab_width);
            p.detail.patch = next;
            p.patch_scroll = UniformListScrollHandle::new();
            p.recompute_diff_find(cx);
            if let Some((target_fp, left, line_no)) = p.annotations.pending_jump.clone()
                && target_fp == change.path.display().to_string()
            {
                p.annotations.pending_jump = None;
                let show_sign =
                    diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style)
                        .show_sign();
                p.reflow(show_sign, syntax_on, tab_width, w, cx);
                if let Some(row_idx) = p.detail.patch.reveal_and_row_for_side_line(left, line_no) {
                    p.patch_scroll
                        .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
                }
            }
            self.focus_if_active(w, cx);
            cx.notify();
            return;
        }
        let snapshot = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        let active_cp = p.checkpoints.active_diff.clone();
        let entry_opt = self.session.profile.as_ref().map(|pr| pr.workspace.clone());
        let cacheable = active_cp.is_none() && matches!(change.side, Side::Commit { .. });
        let dedup = Some(format!(
            "patch:{}:{}:{:?}:{:?}:{ignore_ws}:{}",
            checkout.git_dir.display(),
            change.path.display(),
            change.side,
            conflict,
            active_cp.is_some()
        ));
        cx.notify();
        self.run_read(
            Lane::GitDiff,
            "读取文件差异",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let mut patch = if let (Some(cp_diff), Some(entry)) = (active_cp, entry_opt) {
                    let sides = db.read_checkpoint_sides(
                        &entry,
                        &cp_diff.repo,
                        &cp_diff.worktree_path,
                        &change,
                    );
                    Patch::from_sides(sides, &change, ignore_ws, tab_width)
                } else {
                    let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                    Patch::read_pair(&reader, &snapshot, &change, conflict, ignore_ws, tab_width)
                };
                if syntax_on {
                    patch.ensure_syntax_cache(syntax::Lang::from_path(&change.path));
                }
                Ok(Response::Patch {
                    checkout,
                    change,
                    row,
                    patch: Box::new(patch),
                    cacheable,
                    working_stamp,
                }
                .outcome())
            },
        );
    }

    /// 打开或切换至指定磁盘路径的关联工作树（自动核验归属同一物理仓）。
    pub(super) fn open_worktree(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some(primary) = self
            .session
            .profile
            .as_ref()
            .and_then(|prof| {
                prof.repositories
                    .iter()
                    .find(|co| co.repo == p.snapshot.checkout.repo)
            })
            .cloned()
        else {
            return;
        };
        self.open_repo_worktree(primary, path, w, cx);
    }

    /// 针对任意已登记主仓打开或切换其主检出或关联工作树（供空间总览等跨仓入口复用）。
    pub(super) fn open_repo_worktree(
        &mut self,
        primary: CheckoutIdentity,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary_abs = self
            .session
            .profile
            .as_ref()
            .map(|prof| prof.workspace.root.path.join(&primary.relative_path));
        if primary_abs.as_deref() == Some(path.as_path()) || primary.relative_path == path {
            let q = self.query_for_checkout(primary);
            self.open_or_switch_git(q, w, cx);
            return;
        }
        // 若目标工作树已在页签中打开则直接切换。
        if let Some(p) = &self.git
            && let Some(existing) = p
                .tabs
                .iter()
                .find(|co| {
                    let abs = self
                        .session
                        .profile
                        .as_ref()
                        .map(|prof| prof.workspace.root.path.join(&co.relative_path));
                    abs.as_deref() == Some(path.as_path()) || co.relative_path == path
                })
                .cloned()
        {
            if existing == p.query.checkout {
                self.set_active_view(PrimaryView::Git, cx);
                self.focus_if_active(w, cx);
                cx.notify();
                return;
            }
            let q = self.query_for_checkout(existing);
            self.switch_git_tab(q, w, cx);
            return;
        }
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitLocate,
            "核验并打开工作树",
            Some(format!("wt:{}", path.display())),
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let checkout = reader.resolve_worktree(&primary, &path)?;
                Ok(Response::WorktreeResolved(checkout).outcome())
            },
        );
    }

    /// 按需读取仓库全部文件清单（基于当前选中提交或工作区索引）。
    pub(super) fn load_repo_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        p.mode = GitMode::Files;
        self.request_repo_files(w, cx);
    }

    /// 批注文件列表与仓库预览共用同一只读文件树，不隐式切换当前差异视图。
    fn request_repo_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let checkout = p.query.checkout.clone();
        let oid = p
            .detail
            .commit
            .and_then(|i| p.snapshot.commits.get(i))
            .map(|c| c.oid.clone())
            .or_else(|| p.snapshot.oid.clone());
        if p.repo_files.loaded && p.repo_files.loaded_oid == oid {
            cx.notify();
            return;
        }
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "tree:{}:{}",
            checkout.git_dir.display(),
            oid.as_ref().map_or("working", Oid::as_str)
        ));
        cx.notify();
        self.run_read(
            Lane::GitTree,
            "读取仓库文件",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let files = Arc::new(reader.repo_files(&checkout, oid.as_ref())?);
                Ok(Response::RepoFiles {
                    checkout,
                    oid,
                    files,
                }
                .outcome())
            },
        );
    }

    /// 只读读取仓库全部文件视图中选中的单个文件。
    pub(super) fn load_repo_file_preview(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        if p.annotations
            .preview_jump
            .as_ref()
            .is_some_and(|(fp, _)| fp != &path)
        {
            p.annotations.preview_jump = None;
        }
        p.mode = GitMode::Files;
        p.repo_files.selected = Some(path.clone());
        p.repo_files.preview = None;
        p.repo_files.selection.clear();
        p.repo_files.origins = Arc::new(vec![]);
        p.repo_files.annotate = false;
        let checkout = p.query.checkout.clone();
        let oid = p.repo_files.loaded_oid.clone();
        let catalog = self.session.catalog.clone();
        let syntax_on = self.ui_state.git_syntax_highlight;
        let tab_width = self.ui_state.git_tab_width.clamp(2, 8);
        let dedup = Some(format!(
            "file:{}:{}:{}",
            checkout.git_dir.display(),
            oid.as_ref().map_or("working", Oid::as_str),
            path.display()
        ));
        cx.notify();
        self.run_read(
            Lane::GitFile,
            "读取文件内容",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let preview = reader.read_repo_file(&checkout, oid.as_ref(), &path)?;
                let syntax_cache = if syntax_on {
                    let lang = syntax::Lang::from_path(&path);
                    if lang != syntax::Lang::Plain
                        && let Some(text) = preview.text.as_deref()
                    {
                        let expanded: Vec<String> = text
                            .lines()
                            .map(|raw| diff_selection::expand_tabs(raw, tab_width as usize))
                            .collect();
                        Some((
                            lang,
                            tab_width,
                            Arc::new(syntax::lex_lines(lang, &expanded)),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok(Response::RepoFilePreview {
                    checkout,
                    path,
                    preview,
                    syntax_cache,
                }
                .outcome())
            },
        );
    }

    /// 切换右侧/下方变动详情停靠位置并持久化。
    pub(super) fn toggle_detail_bottom(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.layout.bottom = !p.layout.bottom;
            p.layout.focus_diff = false;
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 拖拽交换左侧分组顺序并即时生效。
    pub(super) fn reorder_ref_section(
        &mut self,
        from: &str,
        to: &str,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        let mut order: Vec<String> = if self.ui_state.git_ref_order.is_empty() {
            DEFAULT_REF_GROUPS
                .iter()
                .map(|(k, _)| (*k).to_owned())
                .collect()
        } else {
            self.ui_state.git_ref_order.clone()
        };
        for (k, _) in DEFAULT_REF_GROUPS {
            if !order.iter().any(|x| x == k) {
                order.push((*k).to_owned());
            }
        }
        let Some(from_idx) = order.iter().position(|x| x == from) else {
            return;
        };
        let Some(to_idx) = order.iter().position(|x| x == to) else {
            return;
        };
        let item = order.remove(from_idx);
        order.insert(to_idx, item);
        self.ui_state.git_ref_order = order;
        self.persist_ui_state(cx);
        self.rebuild_ref_tree(cx);
    }

    /// 相对移动左侧分组。
    pub(super) fn move_ref_section(
        &mut self,
        key: &str,
        delta: isize,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut order: Vec<String> = if self.ui_state.git_ref_order.is_empty() {
            DEFAULT_REF_GROUPS
                .iter()
                .map(|(k, _)| (*k).to_owned())
                .collect()
        } else {
            self.ui_state.git_ref_order.clone()
        };
        for (k, _) in DEFAULT_REF_GROUPS {
            if !order.iter().any(|x| x == k) {
                order.push((*k).to_owned());
            }
        }
        let Some(pos) = order.iter().position(|x| x == key) else {
            return;
        };
        let next = pos as isize + delta;
        if next >= 0 && (next as usize) < order.len() {
            order.swap(pos, next as usize);
            self.ui_state.git_ref_order = order;
            self.persist_ui_state(cx);
            self.rebuild_ref_tree(cx);
        }
    }

    /// 在右侧提交历史中定位指定工作树或引用的最新提交：内存命中即时居中选中，未命中则扩页或临时单分支只读加载。
    pub(super) fn locate_ref_commit(
        &mut self,
        row_key: String,
        target_oid: Oid,
        anchor: Option<Anchor>,
        label: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hit = {
            let Some(p) = &mut self.git else { return };
            p.snapshot.commits.iter().position(|c| c.oid == target_oid)
        };
        if let Some(idx) = hit {
            let mut cleared_filter = false;
            if let Some(p) = &mut self.git
                && !p.visible.contains(&idx)
            {
                if let Some(c) = p.snapshot.commits.get(idx)
                    && p.author.as_ref().is_some_and(|a| a != &c.author)
                {
                    p.author = None;
                    cleared_filter = true;
                }
                if !p.search.read(cx).value().is_empty() {
                    p.search.update(cx, |s, cx| s.set_value("", w, cx));
                    cleared_filter = true;
                }
                if p.found.take().is_some() {
                    cleared_filter = true;
                }
                p.filter(cx);
            }
            self.git_detail(Some(idx), 0, w, cx);
            if let Some(p) = &mut self.git {
                p.focused_ref_key = (!row_key.is_empty()).then_some(row_key);
                if let Some(pos) = p.visible.iter().position(|i| *i == idx) {
                    p.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                }
            }
            let suffix = if cleared_filter {
                "（已清空提交筛选）"
            } else {
                ""
            };
            self.receipt = Some(format!(
                "已定位至「{label}」最新提交 {}{suffix}",
                target_oid.short()
            ));
            cx.notify();
            return;
        }
        let (base_query, current_len, can_expand_current) = {
            let Some(p) = &mut self.git else { return };
            p.focused_ref_key = (!row_key.is_empty()).then_some(row_key.clone());
            let expand = p.snapshot.has_more
                && p.snapshot.commits.len() < 2000
                && anchor
                    .as_ref()
                    .is_none_or(|a| refs::ref_included_in_query(&a.name, &p.query));
            (p.query.clone(), p.snapshot.commits.len(), expand)
        };
        let dedup = Some(format!(
            "locate:{}:{}",
            base_query.checkout.git_dir.display(),
            target_oid.as_str()
        ));
        self.tasks.cancel_lane(Lane::GitPageMore);
        self.tasks.cancel_lane(Lane::GitCommit);
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        self.tasks.cancel_lane(Lane::GitSearch);
        let catalog = self.session.catalog.clone();
        let ref_prefs = self.ui_state.clone();
        let ws_key = self.workspace_key();
        let default_page_size = self.default_page_size();
        let focus_key = (!row_key.is_empty()).then_some(row_key);
        let short_oid = target_oid.short().to_owned();
        cx.notify();
        self.run_read(
            Lane::GitLocate,
            "定位最新提交",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog, cancel);
                let build_loaded = |query: Query,
                                    h: History,
                                    commit_oid: Oid,
                                    receipt: String|
                 -> io::Result<Outcome> {
                    let mut graph_state = GraphState::new();
                    let graph = graph_state.push_commits(&h.commits);
                    let max_lane = graph_state.max_lane();
                    let authors = compute_authors(&h.commits);
                    let (records, annotations) =
                        gitspace_workspace::facade::load_checkout_records_and_annotations(
                            &db,
                            &reader,
                            &h.checkout,
                            ws_key,
                        )?;
                    let managed_review = reader
                        .list_checkout_review_notes(&h.checkout)
                        .ok()
                        .flatten();
                    let tree = tree_with_prefs(&h, records.clone(), &ref_prefs);
                    Ok(Response::Loaded {
                        query: Box::new(query),
                        snapshot: Arc::new(h),
                        graph,
                        graph_state,
                        tree,
                        action_records: records,
                        authors,
                        max_lane,
                        location: Some(Location {
                            mode: GitMode::History,
                            commit: Some(commit_oid),
                            parent: 0,
                            file: None,
                        }),
                        annotations,
                        managed_review,
                        silent: false,
                        locate: Some(LocateHint {
                            ref_key: focus_key.clone(),
                            center_commit: true,
                            receipt: Some(receipt),
                        }),
                    }
                    .outcome())
                };
                if can_expand_current {
                    let mut q = base_query.for_refresh();
                    q.limit = (current_len + 800).clamp(1000, 2000);
                    q.resolve(&reader)?;
                    let h = reader.history_tips(&q.checkout, &q.tips(), q.limit)?;
                    q.validate(&h)?;
                    let effective_oid = anchor
                        .as_ref()
                        .filter(|a| a.name.starts_with("refs/"))
                        .and_then(|a| {
                            h.refs
                                .iter()
                                .find(|r| r.name == a.name)
                                .and_then(|r| r.commit.clone())
                        })
                        .unwrap_or_else(|| target_oid.clone());
                    if h.commits.iter().any(|c| c.oid == effective_oid) {
                        let shown_short = effective_oid.short().to_owned();
                        return build_loaded(
                            q,
                            h,
                            effective_oid,
                            format!("已扩页并定位至「{label}」最新提交 {shown_short}"),
                        );
                    }
                }
                if let Some(mut a) = anchor {
                    let mut q = Query::with_limit(base_query.checkout.clone(), default_page_size);
                    let mut effective_oid = target_oid.clone();
                    if a.name.starts_with("refs/") {
                        let resolved = reader
                            .resolve_ref_anchors(&q.checkout, std::slice::from_ref(&a.name))?;
                        if let Some((name, oid)) = resolved.into_iter().next() {
                            effective_oid = oid.clone();
                            a = Anchor { name, oid };
                        }
                    }
                    q.anchors = vec![a];
                    q.limit = default_page_size;
                    let h = reader.history_tips(&q.checkout, &q.tips(), q.limit)?;
                    q.validate(&h)?;
                    let shown_short = effective_oid.short().to_owned();
                    return build_loaded(
                        q,
                        h,
                        effective_oid,
                        format!("已临时切换至「{label}」视图并定位最新提交 {shown_short}"),
                    );
                }
                Ok(Response::LocateMissed(format!(
                    "工作树「{label}」处于游离提交 {short_oid}，不在当前已载入的 2000 条历史范围内"
                ))
                .outcome())
            },
        );
    }

    /// 按工作区最新的左侧分组排序与显隐配置在内存中同步重建引用树（零 Git/异步往返）。
    pub(super) fn rebuild_ref_tree(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.tree = tree_with_prefs(&p.snapshot, p.action_records.clone(), &self.ui_state);
            p.tree_version = p.tree_version.wrapping_add(1);
            p.nav.filter(&p.tree, cx);
            cx.notify();
        }
    }

    /// 键盘移动、差异/文件选择复制（`⌘C` / `⌘A`）和单击使用相同的文件及提交选择逻辑。
    pub(super) fn navigate_git(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if mods.platform && !mods.alt && !mods.control {
            match key {
                "c" => {
                    if self.git.as_ref().is_some_and(|p| p.mode == GitMode::Files) {
                        if self.copy_repo_file_selection(cx) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if self.copy_diff_selection(false, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if let Some((line_no, text)) = self.git.as_ref().and_then(|p| {
                        p.detail.patch.selected_line.as_ref().map(|s| {
                            (
                                s.line_no,
                                p.detail
                                    .patch
                                    .line_raw_text(s.index)
                                    .unwrap_or_else(|| s.snippet.clone()),
                            )
                        })
                    }) {
                        self.copy_with_receipt(text, format!("已复制当前行 (L{line_no})"), cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                "a" => {
                    if let Some(p) = &mut self.git {
                        if p.mode == GitMode::Files {
                            let lines: Vec<String> = p
                                .repo_files
                                .preview
                                .as_ref()
                                .filter(|prev| !prev.binary)
                                .and_then(|prev| prev.text.as_deref())
                                .map(|t| t.lines().map(str::to_owned).collect())
                                .unwrap_or_default();
                            if p.repo_files.selection.select_all(
                                &lines,
                                self.ui_state.git_tab_width.clamp(2, 8) as usize,
                            ) {
                                cx.stop_propagation();
                                cx.notify();
                            }
                            return;
                        }
                        let split = p.layout.split.unwrap_or(false);
                        let actual_split = p.detail.patch.layout.map_or(split, |l| l.0);
                        if p.detail.patch.select_all(actual_split) {
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    return;
                }
                _ => return,
            }
        }
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let Some(p) = &self.git else { return };
        if key == "space" && p.mode == GitMode::Changes {
            if let Some(row) = p.detail.row {
                self.stage_file_row(row, w, cx);
            }
            return;
        }
        if matches!(key, "[" | "]") {
            self.jump_change(key == "]", cx);
            return;
        }
        if p.mode == GitMode::History && p.layout.detail_focus.is_focused(w) {
            let len = p.detail.files.len();
            if len == 0 {
                return;
            }
            let next = match key {
                "up" => p.detail.row.unwrap_or(0).saturating_sub(1),
                "down" => p.detail.row.map_or(0, |i| (i + 1).min(len - 1)),
                _ => return,
            };
            self.git_patch(next, w, cx);
            return;
        }
        let list_focus = p.layout.list_focus.clone();
        let is_full_search = p.mode == GitMode::History && p.full_search.is_some();
        let (current, len) = match p.mode {
            GitMode::History => {
                if let Some(fs) = &p.full_search {
                    (fs.selected, fs.commits.len())
                } else {
                    (
                        p.visible.iter().position(|i| Some(*i) == p.detail.commit),
                        p.visible.len(),
                    )
                }
            }
            GitMode::Changes => (p.detail.row, p.detail.files.len()),
            GitMode::Files => (
                p.repo_files
                    .selected
                    .as_ref()
                    .and_then(|sel| p.repo_files.filtered.iter().position(|x| x == sel)),
                p.repo_files.filtered.len(),
            ),
        };
        if len == 0 {
            return;
        }
        let next = match key {
            "up" => current.unwrap_or(0).saturating_sub(1),
            "down" => current.map_or(0, |i| (i + 1).min(len - 1)),
            _ => return,
        };
        if !list_focus.is_focused(w) {
            w.focus(&list_focus, cx);
        }
        match p.mode {
            GitMode::History => {
                if is_full_search {
                    self.select_full_search_commit(next, w, cx);
                } else {
                    self.git_detail(Some(p.visible[next]), 0, w, cx);
                }
            }
            GitMode::Changes => self.git_patch(next, w, cx),
            GitMode::Files => {
                if let Some(path) = p.repo_files.filtered.get(next).cloned() {
                    self.load_repo_file_preview(path, w, cx);
                }
            }
        }
    }

    /// 定位并选中指定提交号（用于 Blame 逐行作者点击跳转）。
    pub(super) fn jump_to_commit(&mut self, oid: Oid, w: &mut Window, cx: &mut Context<Self>) {
        let found = self
            .git
            .as_ref()
            .and_then(|p| p.snapshot.commits.iter().position(|c| c.oid == oid));
        if let Some(index) = found {
            self.git_detail(Some(index), 0, w, cx);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(oid.as_str().to_owned()));
            self.receipt = Some(format!(
                "已复制提交号 {}，请载入更多历史或切换引用后定位",
                oid.short()
            ));
            cx.notify();
        }
    }

    /// 在「仓库文件」视图按需切换当前文件的逐行提交信息（Blame）。
    pub(super) fn toggle_repo_file_origins(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let Some(path) = p.repo_files.selected.clone() else {
            return;
        };
        if !p.repo_files.origins.is_empty() {
            p.repo_files.annotate = !p.repo_files.annotate;
            cx.notify();
            return;
        }
        let checkout = p.query.checkout.clone();
        let oid = p.repo_files.loaded_oid.clone();
        if let Some(id) = &oid
            && let Some(cached) = self.git_cache.get_origins(&checkout, id, &path)
        {
            p.repo_files.origins = cached;
            p.repo_files.annotate = true;
            cx.notify();
            return;
        }
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "rf-blame:{}:{}:{:?}",
            checkout.git_dir.display(),
            path.display(),
            oid
        ));
        self.run_read(
            Lane::GitBlame,
            "读取文件逐行提交信息 (Blame)",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let items = LocalWorkspace::with_cancel(db, catalog, cancel).file_origins(
                    &checkout,
                    oid.as_ref(),
                    &path,
                )?;
                Ok(Response::RepoFileOrigins {
                    checkout,
                    path,
                    oid,
                    origins: Arc::new(items),
                }
                .outcome())
            },
        );
    }

    /// 切换到历史页并拉取指定相对路径的完整提交历史（`git log --follow` 追踪重命名）。
    pub(super) fn search_file_history(
        &mut self,
        path: &Path,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let checkout = p.query.checkout.clone();
        let path_buf = path.to_path_buf();
        p.mode = GitMode::History;
        p.detail.clear_files();
        p.detail.row = None;
        p.detail.patch = Patch::default();
        p.file_history = Some(FileHistoryState {
            path: path_buf.clone(),
            commits: Vec::new(),
            selected: None,
            loading: true,
        });
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "file-hist:{}:{}",
            checkout.git_dir.display(),
            path_buf.display()
        ));
        cx.notify();
        self.run_read(
            Lane::GitSearch,
            "读取文件提交历史",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let commits = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .file_history(&checkout, &path_buf, 150)?;
                Ok(Response::FileHistory {
                    checkout,
                    path: path_buf,
                    commits,
                }
                .outcome())
            },
        );
    }

    /// 在文件提交历史视图选中某笔提交并自动打开目标文件差异。
    pub(super) fn open_file_history_commit(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(fh) = &mut p.file_history else {
            return;
        };
        let Some(commit) = fh.commits.get(index).cloned() else {
            return;
        };
        fh.selected = Some(index);
        let target_path = fh.path.clone();
        let checkout = p.query.checkout.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "file-hist-commit:{}:{}",
            checkout.git_dir.display(),
            commit.oid.as_str()
        ));
        cx.notify();
        self.run_read(
            Lane::GitCommit,
            "读取该提交的文件变更",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let files = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .commit_files_for(&checkout, &commit, 0)?;
                Ok(Response::FileHistoryFiles {
                    checkout,
                    files,
                    target_path,
                }
                .outcome())
            },
        );
    }

    /// 返回当前工作区配置的远端获取/拉取分支同步范围。
    fn fetch_scope(&self) -> gitspace_domain::history::FetchScope {
        if self.ui_state.git_pull_all_branches {
            gitspace_domain::history::FetchScope::AllRemoteBranches
        } else {
            gitspace_domain::history::FetchScope::CurrentBranch
        }
    }

    /// 返回当前工作区配置的 Git 拉取整合策略（默认变基）。
    fn pull_strategy(&self) -> gitspace_domain::history::PullStrategy {
        self.ui_state.git_pull_strategy
    }

    /// 切换推送弹窗中的选项开关后，以保留的 `push_options` 重新发起预检。
    pub(super) fn repreview_push_action(
        &mut self,
        remote: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = &mut self.git {
            p.action_modal.kind = GitAction::Push;
            p.action_modal.parameter = cx.new(|cx| InputState::new(w, cx).default_value(remote));
        }
        self.preview_action_inner(true, w, cx);
    }

    /// 只传送已选对象和参数。外部触发时重置推送强推选项，避免 Esc 关闭后泄漏。
    fn preview_action(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.preview_action_inner(false, w, cx);
    }

    /// 内部预检入口；`preserve_push_opts` 仅在推送弹窗内切换选项重算时为 `true`。
    fn preview_action_inner(
        &mut self,
        preserve_push_opts: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !preserve_push_opts
            && let Some(p) = &mut self.git
            && p.action_modal.kind == GitAction::Push
        {
            p.action_modal.push_options.force_with_lease = false;
        }
        let Some(p) = &self.git else { return };
        let h = p.snapshot.clone();
        let q = p.query.clone();
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
        let push_options = p.action_modal.push_options;
        let stash_options = p.action_modal.stash_options.clone();
        let rebase_messages = p.action_modal.rebase_messages.clone();
        let intent = Intent {
            action: p.action_modal.kind,
            parameter: if matches!(
                p.action_modal.kind,
                GitAction::CommitIndex | GitAction::AmendCommit
            ) {
                p.action_modal
                    .multiline
                    .clone()
                    .unwrap_or_else(|| p.action_modal.parameter.read(cx).value().to_string())
            } else {
                p.action_modal.parameter.read(cx).value().to_string()
            },
            commit: p
                .action_modal
                .target
                .clone()
                .or_else(|| p.detail.commit.map(|i| h.commits[i].oid.clone())),
        };
        let co_write = q.checkout.clone();
        self.run_repo_write(&co_write, "复核引用和权限", w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let plan = reader.prepare_action_with(
                h,
                q.tips(),
                q.limit,
                intent,
                gitspace_workspace::ActionPlanOptions {
                    fetch_scope,
                    pull_strategy,
                    push_options,
                    stash_options,
                    rebase_messages,
                },
            )?;
            Ok(Response::Impact(Box::new(plan)).outcome())
        });
    }

    /// 原计划消费一次；成功时复用同次后态快照原地刷新，失败仍触发完整重读以核对现场。
    fn run_action(&mut self, plan: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.session.catalog.clone();
        let action = plan.preview().intent.action;
        let index_only = matches!(
            action,
            GitAction::Stage | GitAction::Unstage | GitAction::StageAll | GitAction::UnstageAll
        );
        let Some(page) = self.git.as_ref() else {
            return;
        };
        let checkout = page.query.checkout.clone();
        let refresh_query = (!index_only).then(|| page.query.for_refresh());
        let prev_location = (!index_only).then(|| page.location());
        let ref_prefs = self.ui_state.clone();
        let ws_key = self.workspace_key();
        let affected_path = matches!(action, GitAction::Stage | GitAction::Unstage)
            .then(|| PathBuf::from(plan.preview().intent.parameter.clone()));
        let was_staged = match action {
            GitAction::Stage | GitAction::StageAll => Some(true),
            GitAction::Unstage | GitAction::UnstageAll => Some(false),
            _ => None,
        };
        let co_write = checkout.clone();
        self.run_repo_write(&co_write, "持锁复核并执行 Git", w, cx, move |db| {
            let reader = LocalWorkspace::new(db.clone(), catalog);
            let mut resolved_query: Option<Query> = None;
            let exec_res = reader.execute_action_with_after(&plan, |r, succeeded| {
                if !succeeded || index_only {
                    return None;
                }
                let mut q = refresh_query.clone()?;
                if q.resolve(r).is_err() {
                    return None;
                }
                let h = match r.history_tips(&q.checkout, &q.tips(), q.limit) {
                    Ok(h) => h,
                    Err(_) => return None,
                };
                if q.validate(&h).is_err() {
                    return None;
                }
                resolved_query = Some(q);
                Some(Ok(h))
            });
            match exec_res {
                Ok((msg, after_history)) => {
                    if index_only {
                        return Ok(Response::StatusRefreshed {
                            checkout,
                            status: after_history.status,
                            message: msg,
                            affected_path,
                            was_staged,
                        }
                        .outcome());
                    }
                    if let Some(q) = resolved_query
                        && let Ok(loaded) = assemble_loaded_response(
                            &db,
                            &reader,
                            q,
                            Arc::new(after_history),
                            prev_location,
                            ws_key,
                            &ref_prefs,
                            false,
                            None,
                        )
                    {
                        return Ok(Response::ExecutedLoaded {
                            checkout,
                            message: msg,
                            loaded: Box::new(loaded),
                        }
                        .outcome());
                    }
                    Ok(Response::Executed {
                        checkout,
                        result: Ok(msg),
                    }
                    .outcome())
                }
                Err(e) => Ok(Response::Executed {
                    checkout,
                    result: Err(e.to_string()),
                }
                .outcome()),
            }
        })
    }

    /// 先丢弃当前检出全部未提交变更（保留 `.gitignore` 忽略项），再沿完整审计链路执行拉取。
    pub(super) fn discard_all_and_pull(
        &mut self,
        remote: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let tips = p.query.tips();
        let limit = p.query.limit;
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
        let co_write = co.clone();
        self.run_repo_write(
            &co_write,
            "丢弃未提交变更并拉取",
            w,
            cx,
            move |db| {
                let reader = LocalWorkspace::new(db, catalog);
                match reader.discard_all_and_pull_with_options(
                    &co,
                    &remote,
                    &tips,
                    limit,
                    fetch_scope,
                    pull_strategy,
                ) {
                    Ok(msg) => Ok(Response::Executed {
                        checkout: co,
                        result: Ok(msg),
                    }
                    .outcome()),
                    Err(e) => Ok(Response::Executed {
                        checkout: co,
                        result: Err(e.to_string()),
                    }
                    .outcome()),
                }
            },
        );
    }

    /// 自动储藏当前未提交变更（含未跟踪文件），执行审计拉取并在成功后恢复储藏。
    pub(super) fn auto_stash_and_pull(
        &mut self,
        remote: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let tips = p.query.tips();
        let limit = p.query.limit;
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
        let co_write = co.clone();
        self.run_repo_write(&co_write, "自动储藏并拉取", w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            match reader.auto_stash_and_pull_with_options(
                &co,
                &remote,
                &tips,
                limit,
                fetch_scope,
                pull_strategy,
            ) {
                Ok(msg) => Ok(Response::Executed {
                    checkout: co,
                    result: Ok(msg),
                }
                .outcome()),
                Err(e) => Ok(Response::Executed {
                    checkout: co,
                    result: Err(e.to_string()),
                }
                .outcome()),
            }
        });
    }

    /// 异步读取指定储藏（`stash@{N}`）变更列表后打开只读预览弹窗。
    pub(super) fn open_stash_preview(
        &mut self,
        selector: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!("stash-preview:{}:{selector}", co.git_dir.display()));
        self.run_read(
            Lane::GitLocate,
            "读取储藏文件预览",
            dedup,
            w,
            cx,
            move |db, _| {
                let changes = LocalWorkspace::new(db, catalog).preview_stash(&co, &selector)?;
                Ok(Response::StashPreviewLoaded {
                    checkout: co,
                    selector,
                    changes,
                }
                .outcome())
            },
        );
    }

    /// 展示指定储藏的只读文件变更列表弹窗。
    fn show_stash_preview_dialog(
        &mut self,
        checkout: CheckoutIdentity,
        selector: String,
        changes: Vec<Change>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &checkout))
        {
            return;
        }
        let title = format!("储藏内容预览 · {selector}（{} 项变更）", changes.len());
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let mut body_inner = v_flex().w_full().min_w_0();
            if changes.is_empty() {
                body_inner =
                    body_inner.child(shell::empty("archive", "该储藏没有文件差异", "", cx));
            } else {
                for (i, c) in changes.iter().enumerate() {
                    let (badge_color, name_color, _) = view::git_change_style(c.code, cx);
                    body_inner = body_inner.child(
                        h_flex()
                            .id(("stash-pv-row", i))
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .h(px(28.))
                            .px_2p5()
                            .gap_2()
                            .items_center()
                            .when(i > 0, |r| {
                                r.border_t_1().border_color(t.border.opacity(0.45))
                            })
                            .child(
                                shell::icon(shell::file_icon(&c.path))
                                    .size(px(13.))
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(name_color)
                                    .child(match &c.previous {
                                        Some(old) => {
                                            format!("{} → {}", old.display(), c.path.display())
                                        }
                                        None => c.path.display().to_string(),
                                    }),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .rounded(px(4.))
                                    .bg(badge_color.opacity(0.14))
                                    .text_color(badge_color)
                                    .text_xs()
                                    .child(c.code.to_string()),
                            ),
                    );
                }
            }
            let body = div()
                .id("stash-preview-body")
                .w_full()
                .max_h(px(360.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(body_inner);
            dialog
                .w(px(580.))
                .title(title.clone())
                .child(
                    div()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border)
                        .bg(shell::elevated_bg(cx))
                        .child(body),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("stash-pv-close")
                            .small()
                            .label("关闭")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
                )
        });
    }

    /// 打开结构化「储藏修改」对话框（支持自定义说明 `-m`、包含未跟踪 `-u` 与 `--keep-index`）。
    pub(super) fn open_stash_save_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let has_untracked = p
            .snapshot
            .status
            .changes
            .iter()
            .any(|c| c.side == Side::New);
        let msg_input = cx.new(|cx| InputState::new(w, cx).placeholder("可选：填写储藏说明 (-m)"));
        let include_untracked = cx.new(|_| has_untracked);
        let keep_index = cx.new(|_| true);
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let u_on = *include_untracked.read(cx);
            let k_on = *keep_index.read(cx);
            let st_u = include_untracked.clone();
            let st_k = keep_index.clone();
            let st_u_ok = include_untracked.clone();
            let st_k_ok = keep_index.clone();
            let msg_ok = msg_input.clone();
            let o_ok = owner.clone();
            dialog
                .w(px(480.))
                .title("储藏修改")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("储藏说明（可选）"),
                                )
                                .child(Input::new(&msg_input).small()),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(div().text_xs().child("包含未跟踪文件 (-u)"))
                                .child(
                                    Button::new("stash-opt-u")
                                        .xsmall()
                                        .when(u_on, |b| b.primary())
                                        .when(!u_on, |b| b.outline())
                                        .label(if u_on { "已开启" } else { "关闭" })
                                        .on_click(move |_, w, cx| {
                                            st_u.update(cx, |v, cx| {
                                                *v = !*v;
                                                cx.notify();
                                            });
                                            w.refresh();
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(div().text_xs().child("保留暂存区条目 (--keep-index)"))
                                .child(
                                    Button::new("stash-opt-k")
                                        .xsmall()
                                        .when(k_on, |b| b.primary())
                                        .when(!k_on, |b| b.outline())
                                        .label(if k_on { "已开启" } else { "关闭" })
                                        .on_click(move |_, w, cx| {
                                            st_k.update(cx, |v, cx| {
                                                *v = !*v;
                                                cx.notify();
                                            });
                                            w.refresh();
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("stash-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("stash-preview")
                                .small()
                                .primary()
                                .label("核对影响并储藏")
                                .on_click(move |_, w, cx| {
                                    let message = msg_ok.read(cx).value().trim().to_owned();
                                    let inc_u = *st_u_ok.read(cx);
                                    let keep_i = *st_k_ok.read(cx);
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            if let Some(p) = &mut v.git {
                                                p.action_modal.kind = GitAction::SaveStash;
                                                p.action_modal.target = None;
                                                p.action_modal.multiline = None;
                                                p.action_modal.parameter =
                                                    cx.new(|cx| InputState::new(w, cx));
                                                p.action_modal.stash_options =
                                                    gitspace_domain::history::StashOptions {
                                                        message,
                                                        include_untracked: inc_u,
                                                        keep_index: keep_i,
                                                    };
                                            }
                                            v.preview_action(w, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开结构化「创建工作树」对话框（分支名 + 自动联动相对目录 + 可选基线）。
    pub(super) fn open_worktree_add_dialog(
        &mut self,
        base: Option<Oid>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let branch_input = cx.new(|cx| InputState::new(w, cx).placeholder("例如 feat/my-task"));
        let path_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(".worktrees/<slug>")
                .default_value(".worktrees/new-task")
        });
        let base_label = base
            .as_ref()
            .map(|o| o.short().to_owned())
            .unwrap_or_else(|| "当前 HEAD".to_owned());
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let br_ok = branch_input.clone();
            let pt_ok = path_input.clone();
            let o_ok = owner.clone();
            let base_ok = base.clone();
            dialog
                .w(px(500.))
                .title("创建隔离工作树")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("基线提交"),
                                )
                                .child(shell::badge(base_label.clone(), shell::Tone::Neutral, cx)),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("新分支名称"),
                                )
                                .child(Input::new(&branch_input).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("目标相对路径"),
                                )
                                .child(Input::new(&path_input).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("wt-add-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("wt-add-ok")
                                .small()
                                .primary()
                                .label("核对影响并创建")
                                .on_click(move |_, w, cx| {
                                    let br = br_ok.read(cx).value().trim().to_owned();
                                    let rel_raw = pt_ok.read(cx).value().trim().to_owned();
                                    let rel =
                                        if rel_raw.is_empty() || rel_raw == ".worktrees/new-task" {
                                            let slug = br.replace('/', "-");
                                            format!(".worktrees/{slug}")
                                        } else {
                                            rel_raw
                                        };
                                    let param = format!("{rel}|{br}");
                                    w.close_dialog(cx);
                                    let b = base_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            v.choose_action(
                                                GitAction::WorktreeAdd,
                                                b,
                                                Some(&param),
                                                w,
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 决策 1A：打开「将主检出未提交变更迁移至新工作树」弹窗。
    pub(super) fn open_migrate_worktree_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let total = p.status.changes.len();
        let branch_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("例如 feat/migrate-wip")
                .default_value("feat/migrate-wip")
        });
        let path_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(".worktrees/feat-migrate-wip")
                .default_value(".worktrees/feat-migrate-wip")
        });
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let br_ok = branch_input.clone();
            let pt_ok = path_input.clone();
            let o_ok = owner.clone();
            let co_ok = co.clone();
            dialog
                .w(px(520.))
                .title("迁移主检出变更至新工作树")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_notice(
                            "shield-alert",
                            format!(
                                "将执行「储藏 {total} 项变更 → 新建工作树与分支 → 弹出储藏」。若新建失败自动回滚；若恢复冲突将保留储藏以防丢失。"
                            ),
                            shell::Tone::Warning,
                            cx,
                        ))
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xs().text_color(t.muted_foreground).child("新分支名称"))
                                .child(Input::new(&branch_input).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xs().text_color(t.muted_foreground).child("工作树相对路径"))
                                .child(Input::new(&path_input).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mig-wt-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mig-wt-ok")
                                .small()
                                .primary()
                                .label("立即迁移至新工作树")
                                .on_click(move |_, w, cx| {
                                    let br = br_ok.read(cx).value().trim().to_owned();
                                    let rel_raw = pt_ok.read(cx).value().trim().to_owned();
                                    let rel = if rel_raw.is_empty() || rel_raw == ".worktrees/feat-migrate-wip" {
                                        format!(".worktrees/{}", br.replace('/', "-"))
                                    } else {
                                        rel_raw
                                    };
                                    w.close_dialog(cx);
                                    let co_run = co_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let catalog = v.session.catalog.clone();
                                        let co_write = co_run.clone();
                                        let rel_path = PathBuf::from(rel);
                                        v.run_repo_write(&co_write, "迁移变更至新工作树", w, cx, move |db| {
                                            let res = LocalWorkspace::new(db, catalog)
                                                .migrate_dirty_to_worktree(&co_run, &br, &rel_path)?;
                                            Ok(Response::WorktreeMigrated {
                                                checkout: res.checkout,
                                                message: res.message,
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 采用冲突文件的当前侧或对方侧并标记已解决。
    pub(super) fn resolve_conflict_side(
        &mut self,
        path: PathBuf,
        side: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let label = if side == "ours" {
            "采用当前侧解决冲突"
        } else {
            "采用对方侧解决冲突"
        };
        let co_write = co.clone();
        self.run_repo_write(&co_write, label, w, cx, move |db| {
            LocalWorkspace::new(db, catalog).resolve_conflict_side(&co, &path, side)?;
            Ok(Response::Executed {
                checkout: co,
                result: Ok(format!(
                    "已按{}处理并暂存 {}",
                    if side == "ours" {
                        "当前侧"
                    } else {
                        "对方侧"
                    },
                    path.display()
                )),
            }
            .outcome())
        });
    }

    /// 受控执行进行中 Git 操作的继续、跳过、中止或仅清理状态标记（无论成败均刷新快照）。
    pub(super) fn control_git_operation(
        &mut self,
        op_label: String,
        action: gitspace_workspace::OperationAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let toolchain = self.load_workspace_toolchain();
        let label: &'static str = match action {
            gitspace_workspace::OperationAction::Continue => "继续进行中的 Git 操作",
            gitspace_workspace::OperationAction::ContinueAllowEmpty => "保留空提交并继续",
            gitspace_workspace::OperationAction::Skip => "跳过当前提交",
            gitspace_workspace::OperationAction::Abort => {
                if op_label == "二分定位" {
                    "退出二分定位"
                } else {
                    "中止进行中的 Git 操作"
                }
            }
            gitspace_workspace::OperationAction::Quit => "清理 Git 操作状态标记",
        };
        let co_write = co.clone();
        self.run_repo_write(&co_write, label, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .control_git_operation(&co, action, Some(&toolchain))
                .map_err(|e| e.to_string());
            Ok(Response::Executed {
                checkout: co,
                result: res,
            }
            .outcome())
        });
    }

    /// 删除/修改冲突中一键删除文件并标记已解决。
    pub(super) fn resolve_conflict_delete(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let co_write = co.clone();
        self.run_repo_write(
            &co_write,
            "删除冲突文件并标记已解决",
            w,
            cx,
            move |db| {
                LocalWorkspace::new(db, catalog).resolve_conflict_delete(&co, &path)?;
                Ok(Response::Executed {
                    checkout: co,
                    result: Ok(format!("已删除并标记已解决 {}", path.display())),
                }
                .outcome())
            },
        );
    }

    /// 打开三方冲突工作台弹窗：展示 Base/Ours/Theirs 阶段状态、删除/修改引导、逐块采纳卡片与实时合并结果编辑器。
    /// 异步读取三方冲突快照（Base / Ours / Theirs / Working）后打开冲突工作台弹窗。
    pub(super) fn open_conflict_editor(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let op_external = p.status.operation_external;
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "conflict-editor:{}:{}",
            co.git_dir.display(),
            path.display()
        ));
        self.run_read(
            Lane::GitLocate,
            "读取三方冲突内容",
            dedup,
            w,
            cx,
            move |db, _| {
                let three_way =
                    LocalWorkspace::new(db, catalog).read_conflict_three_way(&co, &path)?;
                Ok(Response::ConflictEditorLoaded {
                    checkout: co,
                    path,
                    op_external,
                    three_way: Box::new(three_way),
                }
                .outcome())
            },
        );
    }

    /// 展示三方冲突工作台弹窗。
    fn show_conflict_editor_dialog(
        &mut self,
        co: CheckoutIdentity,
        path: PathBuf,
        op_external: bool,
        three_way: gitspace_workspace::ConflictThreeWay,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &co))
        {
            return;
        }
        let is_delete_modify =
            !three_way.has_ours || !three_way.has_theirs || three_way.working.is_none();
        let initial = three_way.working.clone().unwrap_or_default();
        let editor = cx.new(|cx| {
            gpui_kit::component::input::EditorState::new(w, cx)
                .line_number(true)
                .default_value(initial)
        });
        let title = format!("三方冲突工作台 · {}", path.display());
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let has_base = three_way.has_base;
        let has_ours = three_way.has_ours;
        let has_theirs = three_way.has_theirs;
        let bin_or_big = three_way.binary_or_oversize;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let live_text = editor.read(cx).value().to_string();
            let hunks = gitspace_domain::review::parse_conflict_hunks(&live_text);
            let remaining = hunks.len();
            let has_any = has_conflict_markers(&live_text);
            let ed_ours = editor.clone();
            let ed_theirs = editor.clone();
            let ed_both = editor.clone();
            let ed_next = editor.clone();
            let ed_save = editor.clone();
            let ed_mark = editor.clone();
            let o1 = owner.clone();
            let o2 = owner.clone();
            let o_dm_ours = owner.clone();
            let o_dm_theirs = owner.clone();
            let o_dm_del = owner.clone();
            let p1 = path.clone();
            let p2 = path.clone();
            let p_dm1 = path.clone();
            let p_dm2 = path.clone();
            let p_dm3 = path.clone();
            let co1 = co.clone();
            let co2 = co.clone();

            let stage_bar = h_flex()
                .w_full()
                .pb_2()
                .gap_2()
                .items_center()
                .child(shell::badge(
                    if has_base { "基线 (Base) · 存在" } else { "基线 (Base) · 无" },
                    if has_base { shell::Tone::Neutral } else { shell::Tone::Warning },
                    cx,
                ))
                .child(shell::badge(
                    if has_ours { "当前侧 (Ours) · 存在" } else { "当前侧 (Ours) · 已删除" },
                    if has_ours { shell::Tone::Success } else { shell::Tone::Danger },
                    cx,
                ))
                .child(shell::badge(
                    if has_theirs { "对方侧 (Theirs) · 存在" } else { "对方侧 (Theirs) · 已删除" },
                    if has_theirs { shell::Tone::Primary } else { shell::Tone::Danger },
                    cx,
                ))
                .when(bin_or_big, |r| {
                    r.child(shell::badge("含二进制或超限内容", shell::Tone::Warning, cx))
                });

            let dm_banner = is_delete_modify.then(|| {
                h_flex()
                    .w_full()
                    .mb_2()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(t.warning.opacity(0.35))
                    .bg(t.warning.opacity(0.08))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(t.foreground)
                            .child("检测到删除/修改冲突：可直接按侧保留，或删除文件并标记已解决。"),
                    )
                    .child(
                        Button::new("cf-dm-ours")
                            .xsmall()
                            .outline()
                            .disabled(op_external)
                            .label("采纳当前侧")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let p = p_dm1.clone();
                                let _ = o_dm_ours.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.resolve_conflict_side(p, "ours", w, cx);
                                    }
                                });
                            }),
                    )
                    .child(
                        Button::new("cf-dm-theirs")
                            .xsmall()
                            .outline()
                            .disabled(op_external)
                            .label("采纳对方侧")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let p = p_dm2.clone();
                                let _ = o_dm_theirs.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.resolve_conflict_side(p, "theirs", w, cx);
                                    }
                                });
                            }),
                    )
                    .child(
                        Button::new("cf-dm-delete")
                            .xsmall()
                            .danger()
                            .disabled(op_external)
                            .label("删除文件并标记已解决")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let p = p_dm3.clone();
                                let _ = o_dm_del.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.resolve_conflict_delete(p, w, cx);
                                    }
                                });
                            }),
                    )
            });

            let toolbar = h_flex()
                .w_full()
                .pb_2()
                .gap_1p5()
                .items_center()
                .child(shell::badge(
                    if remaining > 0 {
                        format!("剩余 {remaining} 处冲突")
                    } else if has_any {
                        "存在残缺冲突标记".to_owned()
                    } else {
                        "已无残留冲突标记".to_owned()
                    },
                    if remaining > 0 || has_any {
                        shell::Tone::Warning
                    } else {
                        shell::Tone::Success
                    },
                    cx,
                ))
                .child(div().flex_1())
                .child(
                    Button::new("cf-ours-all")
                        .xsmall()
                        .outline()
                        .label("全部采纳当前侧")
                        .disabled(op_external || remaining == 0)
                        .on_click(move |_, w, cx| {
                            ed_ours.update(cx, |ed, cx| {
                                let next = resolve_conflict_markers(
                                    ed.value().as_ref(),
                                    ConflictBatchMode::Ours,
                                );
                                ed.set_value(next, w, cx);
                            });
                        }),
                )
                .child(
                    Button::new("cf-theirs-all")
                        .xsmall()
                        .outline()
                        .label("全部采纳对方侧")
                        .disabled(op_external || remaining == 0)
                        .on_click(move |_, w, cx| {
                            ed_theirs.update(cx, |ed, cx| {
                                let next = resolve_conflict_markers(
                                    ed.value().as_ref(),
                                    ConflictBatchMode::Theirs,
                                );
                                ed.set_value(next, w, cx);
                            });
                        }),
                )
                .child(
                    Button::new("cf-both-all")
                        .xsmall()
                        .outline()
                        .label("保留双方合并")
                        .disabled(op_external || remaining == 0)
                        .on_click(move |_, w, cx| {
                            ed_both.update(cx, |ed, cx| {
                                let next = resolve_conflict_markers(
                                    ed.value().as_ref(),
                                    ConflictBatchMode::Both,
                                );
                                ed.set_value(next, w, cx);
                            });
                        }),
                )
                .child(
                    Button::new("cf-next")
                        .xsmall()
                        .ghost()
                        .label("定位下一冲突")
                        .disabled(!has_any)
                        .on_click(move |_, w, cx| {
                            ed_next.update(cx, |ed, cx| {
                                let text = ed.value().to_string();
                                let cur_line = ed.cursor_position().line as usize + 1;
                                if let Some(target) = next_conflict_line(&text, cur_line) {
                                    let mut pos = ed.cursor_position();
                                    pos.line = target.saturating_sub(1) as u32;
                                    pos.character = 0;
                                    ed.set_cursor_position(pos, w, cx);
                                }
                            });
                        }),
                );

            let hunk_cards = (!hunks.is_empty()).then(|| {
                let preview_lines = |s: &str| -> String {
                    let mut out: Vec<&str> = s.lines().take(5).collect();
                    let extra = s.lines().count().saturating_sub(5);
                    let mut joined = out.join("\n");
                    if extra > 0 {
                        out.clear();
                        joined.push_str(&format!("\n… (+{extra} 行)"));
                    }
                    if joined.is_empty() {
                        "（空）".to_owned()
                    } else {
                        joined
                    }
                };
                let mut list = v_flex()
                    .id("cf-hunk-cards")
                    .w_full()
                    .min_w_0()
                    .max_h(px(210.))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .gap_1p5()
                    .mb_2();
                for h in &hunks {
                    let idx = h.index;
                    let has_h_base = h.base.is_some();
                    let ed_h_ours = editor.clone();
                    let ed_h_theirs = editor.clone();
                    let ed_h_both = editor.clone();
                    let ed_h_base = editor.clone();
                    let cols = h_flex()
                        .w_full()
                        .gap_1p5()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .p_1p5()
                                .rounded(px(4.))
                                .bg(t.success.opacity(0.08))
                                .border_1()
                                .border_color(t.success.opacity(0.28))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.success)
                                        .child(format!("Ours · {}", h.ours_label)),
                                )
                                .child(
                                    div()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(px(11.))
                                        .whitespace_normal()
                                        .child(preview_lines(&h.ours)),
                                ),
                        )
                        .when_some(h.base.as_deref(), |row, b_txt| {
                            row.child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .p_1p5()
                                    .rounded(px(4.))
                                    .bg(t.muted.opacity(0.35))
                                    .border_1()
                                    .border_color(t.border)
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.muted_foreground)
                                            .child("Base"),
                                    )
                                    .child(
                                        div()
                                            .font_family(t.mono_font_family.clone())
                                            .text_size(px(11.))
                                            .whitespace_normal()
                                            .child(preview_lines(b_txt)),
                                    ),
                            )
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .p_1p5()
                                .rounded(px(4.))
                                .bg(t.link.opacity(0.08))
                                .border_1()
                                .border_color(t.link.opacity(0.28))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.link)
                                        .child(format!("Theirs · {}", h.theirs_label)),
                                )
                                .child(
                                    div()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(px(11.))
                                        .whitespace_normal()
                                        .child(preview_lines(&h.theirs)),
                                ),
                        );
                    list = list.child(
                        v_flex()
                            .w_full()
                            .p_2()
                            .gap_1p5()
                            .rounded_md()
                            .border_1()
                            .border_color(t.border)
                            .bg(shell::elevated_bg(cx))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!(
                                                "冲突 #{}（L{}–L{}）",
                                                idx + 1,
                                                h.start_line,
                                                h.end_line
                                            )),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cf-h-ours-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .disabled(op_external)
                                            .label("采纳当前")
                                            .on_click(move |_, w, cx| {
                                                ed_h_ours.update(cx, |ed, cx| {
                                                    if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                        ed.value().as_ref(),
                                                        idx,
                                                        gitspace_domain::review::ConflictChoice::Ours,
                                                    ) {
                                                        ed.set_value(next, w, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cf-h-theirs-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .disabled(op_external)
                                            .label("采纳对方")
                                            .on_click(move |_, w, cx| {
                                                ed_h_theirs.update(cx, |ed, cx| {
                                                    if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                        ed.value().as_ref(),
                                                        idx,
                                                        gitspace_domain::review::ConflictChoice::Theirs,
                                                    ) {
                                                        ed.set_value(next, w, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cf-h-both-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .disabled(op_external)
                                            .label("保留双方")
                                            .on_click(move |_, w, cx| {
                                                ed_h_both.update(cx, |ed, cx| {
                                                    if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                        ed.value().as_ref(),
                                                        idx,
                                                        gitspace_domain::review::ConflictChoice::Both,
                                                    ) {
                                                        ed.set_value(next, w, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .when(has_h_base, |row| {
                                        row.child(
                                            Button::new(SharedString::from(format!("cf-h-base-{idx}")))
                                                .xsmall()
                                                .ghost()
                                                .disabled(op_external)
                                                .label("采纳基线")
                                                .on_click(move |_, w, cx| {
                                                    ed_h_base.update(cx, |ed, cx| {
                                                        if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                            ed.value().as_ref(),
                                                            idx,
                                                            gitspace_domain::review::ConflictChoice::Base,
                                                        ) {
                                                            ed.set_value(next, w, cx);
                                                        }
                                                    });
                                                }),
                                        )
                                    }),
                            )
                            .child(cols),
                    );
                }
                list
            });

            dialog
                .w(px(960.))
                .title(title.clone())
                .when(op_external, |d| {
                    d.child(
                        div().mb_2().child(shell::dialog_notice(
                            "shield-alert",
                            "检测到归属不明的外部 Git 操作或索引锁，当前冲突工作台为只读模式，请在原外部工具处理。",
                            shell::Tone::Warning,
                            cx,
                        )),
                    )
                })
                .child(stage_bar)
                .when_some(dm_banner, |d, b| d.child(b))
                .child(toolbar)
                .when_some(hunk_cards, |d, cards| d.child(cards))
                .child(gpui_kit::component::input::Editor::new(&editor).h(px(300.)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cf-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cf-save")
                                .small()
                                .outline()
                                .disabled(op_external)
                                .label("仅保存文件")
                                .on_click(move |_, w, cx| {
                                    let text = ed_save.read(cx).value().to_string();
                                    w.close_dialog(cx);
                                    let p1 = p1.clone();
                                    let co1 = co1.clone();
                                    let _ = o1.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let cat = v.session.catalog.clone();
                                        let co_write = co1.clone();
                                        v.run_repo_write(&co_write, "保存冲突文件", w, cx, move |db| {
                                            LocalWorkspace::new(db, cat).save_conflict_file(&co1, &p1, &text, false)?;
                                            Ok(Response::Executed {
                                                checkout: co1,
                                                result: Ok(format!("已保存 {}", p1.display())),
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        )
                        .child(
                            Button::new("cf-resolve")
                                .small()
                                .primary()
                                .disabled(op_external || has_any)
                                .when(has_any && !op_external, |b| {
                                    b.tooltip("仍存在冲突标记（<<<<<<< / ||||||| / ======= / >>>>>>>），清理后方可标记已解决")
                                })
                                .label("保存并标记已解决")
                                .on_click(move |_, w, cx| {
                                    let text = ed_mark.read(cx).value().to_string();
                                    if has_conflict_markers(&text) {
                                        let _ = o2.update(cx, |v, cx| {
                                            v.error = Some("仍包含冲突标记（<<<<<<< / ||||||| / ======= / >>>>>>>），请清理后再标记已解决。".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let p2 = p2.clone();
                                    let co2 = co2.clone();
                                    let _ = o2.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let cat = v.session.catalog.clone();
                                        let co_write = co2.clone();
                                        v.run_repo_write(&co_write, "保存并暂存冲突文件", w, cx, move |db| {
                                            LocalWorkspace::new(db, cat).save_conflict_file(&co2, &p2, &text, true)?;
                                            Ok(Response::Executed {
                                                checkout: co2,
                                                result: Ok(format!("已解决并暂存 {}", p2.display())),
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 确保当前检出拥有已激活的真终端会话（无则自动启动持久交互式 Shell）。
    pub(super) fn ensure_active_terminal_shell(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let existing = p
            .term
            .active_bg_run
            .filter(|id| self.bg_run_by_id(*id).is_some())
            .or_else(|| {
                self.latest_bg_for_checkout(&p.snapshot.checkout)
                    .map(|r| r.id)
            });
        if let Some(id) = existing {
            let focus = self
                .bg_run_by_id(id)
                .map(|r| r.terminal.read(cx).focus_handle());
            if let Some(p) = &mut self.git {
                p.term.active_bg_run = Some(id);
                p.term.open = true;
            }
            if let Some(fh) = focus {
                w.focus(&fh, cx);
            }
            cx.notify();
            return;
        }
        let checkout = p.snapshot.checkout.clone();
        let cwd = prof.workspace.root.path.join(&checkout.relative_path);
        let id = self.start_terminal_session(checkout, cwd, w, cx);
        if let Some(p) = &mut self.git {
            p.term.active_bg_run = Some(id);
            p.term.open = true;
        }
        cx.notify();
    }

    /// 读取当前工作区 CI/CD 工具链配置（失败回退默认继承登录 Shell + mise）。
    pub(super) fn load_workspace_toolchain(&self) -> gitspace_workspace::CicdToolchainConfig {
        self.workspace_db()
            .ok()
            .and_then(|db| {
                self.workspace_key()
                    .and_then(|k| db.load_cicd_config(k).ok())
            })
            .map(|c| c.toolchain)
            .unwrap_or_default()
    }

    /// 中止当前正在查看的单仓终端命令。
    pub(super) fn stop_repo_terminal(&mut self, cx: &mut Context<Self>) {
        let target = self.git.as_ref().and_then(|p| p.term.active_bg_run);
        if let Some(id) = target {
            self.stop_background_run(id, cx);
        }
    }

    /// 共用的单仓终端流式执行调度：委托工作区级后台 PTY 会话管理器，切标签/视图不丢失进程。
    #[allow(clippy::too_many_arguments)]
    fn spawn_git_terminal_exec(
        &mut self,
        title: Option<String>,
        display_cmd: String,
        cwd: PathBuf,
        checkout: CheckoutIdentity,
        argv_or_shell: Result<Vec<String>, String>,
        _clear_input: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.start_background_run(
            title,
            display_cmd.clone(),
            checkout,
            cwd,
            argv_or_shell,
            w,
            cx,
        );
        if let Some(p) = &mut self.git {
            p.term.history.retain(|s| s != &display_cmd);
            p.term.history.insert(0, display_cmd);
            p.term.history.truncate(16);
            p.term.active_bg_run = Some(id);
            p.term.open = true;
        }
        cx.notify();
    }

    /// 解析检出所属主仓的相对路径键（工作树目录映射到主仓配置键，如 `"."`）。
    pub(super) fn primary_repo_rel(&self, co: &CheckoutIdentity) -> String {
        self.session
            .profile
            .as_ref()
            .map(|prof| resolve_primary_repo_rel(&prof.repositories, co))
            .unwrap_or_else(|| co.relative_path.display().to_string())
    }

    /// 仅重新读取当前检出的快捷命令列表（后台异步读取，不阻塞 UI 线程且校验检出与代次）。
    pub(super) fn reload_git_quick_commands(&mut self, cx: &mut Context<Self>) {
        let (Some(prof), Some(co), Ok(db)) = (
            self.session.profile.as_ref(),
            self.git.as_ref().map(|p| p.snapshot.checkout.clone()),
            self.workspace_db(),
        ) else {
            return;
        };
        let ws_key = prof.workspace.key;
        let checkout_root = prof.workspace.root.path.join(&co.relative_path);
        let repo_rel = self.primary_repo_rel(&co);
        let order = self.ui_state.repo_command_order.get(&repo_rel).cloned();
        self.git_quick_cmds_seq = self.git_quick_cmds_seq.wrapping_add(1);
        let seq = self.git_quick_cmds_seq;
        let task = cx.background_spawn(async move {
            let Ok(policy) = gitspace_workspace::repo_ops::read_ops_policy(&db, ws_key) else {
                return vec![];
            };
            let (mut cmds, _) = gitspace_workspace::repo_ops::assemble_repo_commands_full(
                &db,
                ws_key,
                &checkout_root,
                &repo_rel,
                &policy,
            );
            if let Some(order) = order {
                gitspace_workspace::apply_repo_command_order(&mut cmds, &order);
            }
            cmds.into_iter()
                .filter(|cmd| {
                    cmd.show_in_shortcuts && !cmd.hidden && !cmd.disabled && !cmd.args.is_empty()
                })
                .collect()
        });
        cx.spawn(async move |owner, cx| {
            let cmds = task.await;
            let _ = owner.update(cx, |v, cx| {
                if v.workspace_key() != Some(ws_key) || v.git_quick_cmds_seq != seq {
                    return;
                }
                if let Some(p) = &mut v.git
                    && Self::same_checkout(&p.query.checkout, &co)
                {
                    p.quick_cmds = cmds;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 刷新工作区变更页快捷栏所需的命令列表，并在尚未加载需求库时静默读取。
    pub(super) fn refresh_changes_context(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.reload_git_quick_commands(cx);
        if self.board.is_none() {
            self.read_work(false, w, cx);
        }
    }

    /// 以结构化参数（不经 shell 拼接）在当前检出目录流式运行快捷命令并输出到后台会话终端。
    pub(super) fn run_repo_argv(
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
    fn persist_git_annotations(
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
    fn now_annotation_timestamp() -> String {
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
    pub(super) fn open_line_annotation_dialog(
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
    pub(super) fn toggle_annotation_resolved(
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
    pub(super) fn retry_annotation_sync(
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
    pub(super) fn recover_review_notes(&mut self, w: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn reanchor_annotation(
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
    pub(super) fn delete_annotation(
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
    pub(super) fn jump_to_annotation(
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
            let tab_width = self.ui_state.git_tab_width;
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
    pub(super) fn copy_open_annotations_markdown(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn confirm_git_quick_command(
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
    pub(super) fn open_external_terminal(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn generate_commit_message(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.generate_commit_message_with_options(None, w, cx);
    }

    /// 带可选微调指令触发流式可取消的 AI 提交说明生成（绝不自动提交或推送）。
    pub(super) fn generate_commit_message_with_options(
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
    pub(super) fn run_pre_commit_risk_check(&mut self, w: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn open_risk_report_dialog(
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
    fn jump_to_staged_file_line(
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
    fn add_annotation_from_risk_finding(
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
    fn insert_annotation_from_risk_finding(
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
                                if let Some(items) = next_items {
                                    let _ = v.persist_git_annotations(&items, cx);
                                }
                                v.receipt =
                                    Some(format!("本地批注已保存；需求审阅文档未同步：{msg}"));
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
enum ConflictBatchMode {
    Ours,
    Theirs,
    Both,
}

/// 判断文本中是否仍包含任意 Git 冲突标记行。
fn has_conflict_markers(text: &str) -> bool {
    gitspace_domain::review::has_any_conflict_marker(text)
}

/// 统计完整成对的 Git 冲突块数量（兼容标准二路与 diff3 三路标记）。
#[cfg(test)]
fn count_conflict_blocks(text: &str) -> usize {
    gitspace_domain::review::parse_conflict_hunks(text).len()
}

/// 批量按指定策略消解全部完整冲突块；未闭合的异常块原样保留以防误删。
fn resolve_conflict_markers(text: &str, mode: ConflictBatchMode) -> String {
    let choice = match mode {
        ConflictBatchMode::Ours => gitspace_domain::review::ConflictChoice::Ours,
        ConflictBatchMode::Theirs => gitspace_domain::review::ConflictChoice::Theirs,
        ConflictBatchMode::Both => gitspace_domain::review::ConflictChoice::Both,
    };
    gitspace_domain::review::resolve_all_conflict_hunks(text, choice)
}

/// 返回 `after_line_1based` 之后下一个冲突起点（1-based）；若到达末尾则环绕回第一处。
fn next_conflict_line(text: &str, after_line_1based: usize) -> Option<usize> {
    gitspace_domain::review::next_conflict_marker_line(text, after_line_1based)
}

/// 从终端编译/报错行提取安全的仓库相对路径与可选行号（忽略 URL 与越界路径）。
#[cfg(test)]
fn extract_repo_location(line: &str) -> Option<(PathBuf, Option<usize>)> {
    for token in line.split_whitespace() {
        let trimmed = token
            .trim_matches(|c: char| {
                matches!(c, '`' | '"' | '\'' | ',' | ';' | '[' | ']' | '(' | ')')
            })
            .trim_end_matches(':');
        if trimmed.is_empty()
            || trimmed.contains("://")
            || trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || trimmed.chars().any(char::is_control)
        {
            continue;
        }
        // 支持 `path/file.rs:12:5` 与 `path/file.ts(12,5)` 两种常见格式。
        let (raw_path, raw_line) = if let Some((p, rest)) = trimmed.split_once('(')
            && let Some(nums) = rest.strip_suffix(')')
        {
            let first_num = nums.split(',').next().and_then(|n| n.parse::<usize>().ok());
            (p, first_num)
        } else {
            let mut parts = trimmed.split(':');
            let p = parts.next().unwrap_or("");
            let n = parts.next().and_then(|s| s.parse::<usize>().ok());
            (p, n)
        };
        if raw_path.is_empty() || raw_path.starts_with('/') || raw_path.contains("..") {
            continue;
        }
        if !raw_path.contains('/') && Path::new(raw_path).extension().is_none() {
            continue;
        }
        let path = Path::new(raw_path);
        if path.components().count() == 0
            || !path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            continue;
        }
        // 至少要有扩展名或带行号的相对路径，避免把 `a/b` 等普通命令片段误判为报错文件。
        if path.extension().is_none() && raw_line.is_none() {
            continue;
        }
        return Some((path.to_path_buf(), raw_line));
    }
    None
}

/// 解析检出在已登记主仓集合中对应的配置键（优先完整物理仓键，其次同工作区内公共目录路径或非零文件号匹配）。
fn resolve_primary_repo_rel(repositories: &[CheckoutIdentity], co: &CheckoutIdentity) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟筛选与暂存结果回流，不启动桌面或触碰实际 Git 索引。
    #[::core::prelude::v1::test]
    fn filtered_review_keeps_hidden_files_out_of_index_and_navigation() {
        use gitspace_domain::history::ReviewFilter;
        let change = |side, path: &str| Change {
            side,
            code: 'M',
            path: PathBuf::from(path),
            previous: None,
        };
        let files = [
            change(Side::Index, "src/a.rs"),
            change(Side::Working, "tests/file.rs"),
            change(Side::New, "src/b.rs"),
            change(Side::Working, "build/out.js"),
            change(Side::Conflict, "source.rs"),
        ];
        let visible: Vec<_> = files
            .iter()
            .enumerate()
            .filter(|(_, c)| ReviewFilter::WithoutTests.includes(&c.path))
            .map(|(i, _)| i)
            .collect();
        let generated = vec!["build/out.js".to_owned()];
        assert_eq!(
            filtered_index_paths(&files, &visible, true, &generated),
            vec![PathBuf::from("src/b.rs")]
        );
        assert_eq!(
            filtered_index_paths(&files, &visible, false, &generated),
            vec![PathBuf::from("src/a.rs")]
        );
        assert_eq!(
            next_review_row(&files, &visible, 1, Some(false), Some(&files[0])),
            Some(2)
        );
        assert_eq!(
            next_review_row(&files, &[0], 1, Some(false), Some(&files[0])),
            Some(0)
        );
        assert_eq!(next_review_row(&files, &[], 0, None, None), None);
    }

    /// 验证冲突块计数、批量解决（含 diff3 与未闭合块保护）及环绕定位。
    #[::core::prelude::v1::test]
    fn conflict_marker_helpers_handle_standard_diff3_and_unclosed() {
        let sample = "head\n<<<<<<< HEAD\nours\n||||||| base\nold\n=======\ntheirs\n>>>>>>> topic\nmid\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> feat\ntail\n";
        assert!(has_conflict_markers(sample));
        assert_eq!(count_conflict_blocks(sample), 2);
        assert_eq!(next_conflict_line(sample, 0), Some(2));
        assert_eq!(next_conflict_line(sample, 2), Some(10));
        assert_eq!(next_conflict_line(sample, 10), Some(2));

        let ours = resolve_conflict_markers(sample, ConflictBatchMode::Ours);
        assert_eq!(ours, "head\nours\nmid\na\ntail\n");
        assert!(!has_conflict_markers(&ours));

        let theirs = resolve_conflict_markers(sample, ConflictBatchMode::Theirs);
        assert_eq!(theirs, "head\ntheirs\nmid\nb\ntail\n");

        let both = resolve_conflict_markers(sample, ConflictBatchMode::Both);
        assert_eq!(both, "head\nours\ntheirs\nmid\na\nb\ntail\n");

        let unclosed = "top\n<<<<<<< HEAD\nkeep me\n";
        assert_eq!(
            resolve_conflict_markers(unclosed, ConflictBatchMode::Ours),
            unclosed
        );
    }

    /// 验证终端报错路径提取能识别常见格式并拒绝 URL、绝对路径与越界路径。
    #[::core::prelude::v1::test]
    fn extract_repo_location_parses_safe_relative_paths() {
        assert_eq!(
            extract_repo_location(" --> crates/desktop/src/main.rs:42:10"),
            Some((PathBuf::from("crates/desktop/src/main.rs"), Some(42)))
        );
        assert_eq!(
            extract_repo_location("error in src/app.ts(15,3): bad type"),
            Some((PathBuf::from("src/app.ts"), Some(15)))
        );
        assert_eq!(
            extract_repo_location("see https://example.com/foo/bar.rs:10"),
            None
        );
        assert_eq!(extract_repo_location("at /abs/path/file.rs:8"), None);
        assert_eq!(extract_repo_location("at ../secret/file.rs:8"), None);
    }

    fn test_checkout(rel: &str, primary: bool) -> CheckoutIdentity {
        let ws = gitspace_domain::WorkspaceKey::fresh();
        let common_path = PathBuf::from(format!("/tmp/ws-demo/.git/{rel}"));
        let git_dir = if primary {
            common_path.clone()
        } else {
            PathBuf::from(format!("/tmp/ws-demo/.git/worktrees/{rel}"))
        };
        CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws,
                common: gitspace_domain::DirectoryIdentity {
                    path: common_path,
                    inode: 1,
                    created: None,
                },
            },
            git_dir,
            relative_path: PathBuf::from(rel),
        }
    }

    /// 验证同需求工作树自动插入到既有页签组末尾，并且只有 ≥2 成员时才成组。
    #[::core::prelude::v1::test]
    fn git_tab_grouping_inserts_adjacent_and_dissolves_singletons() {
        let req_map = |co: &CheckoutIdentity| -> Option<(String, String)> {
            let s = co.relative_path.display().to_string();
            if s.contains("REQ-20261222-001") {
                Some(("REQ-20261222-001".to_owned(), "联调".to_owned()))
            } else if s.contains("REQ-20261222-002") {
                Some(("REQ-20261222-002".to_owned(), "单仓".to_owned()))
            } else {
                None
            }
        };
        let a1 = test_checkout(".worktrees/REQ-20261222-001__联调/repo-a", false);
        let primary = test_checkout("repo-main", true);
        let a2 = test_checkout(".worktrees/REQ-20261222-001__联调/repo-b", false);
        let b1 = test_checkout(".worktrees/REQ-20261222-002__单仓/repo-c", false);

        let mut tabs = vec![];
        insert_tab_grouped(&mut tabs, a1.clone(), |c| req_map(c).map(|(id, _)| id));
        insert_tab_grouped(&mut tabs, primary.clone(), |c| req_map(c).map(|(id, _)| id));
        insert_tab_grouped(&mut tabs, a2.clone(), |c| req_map(c).map(|(id, _)| id));
        insert_tab_grouped(&mut tabs, b1.clone(), |c| req_map(c).map(|(id, _)| id));
        // a2 应紧跟在 a1 后面，位于 primary 之前。
        assert_eq!(tabs, vec![a1.clone(), a2.clone(), primary, b1]);

        let items = plan_tab_strip(&tabs, req_map);
        assert_eq!(
            items,
            vec![
                TabStripItem::Group {
                    req_id: "REQ-20261222-001".to_owned(),
                    title: "联调".to_owned(),
                    members: vec![0, 1],
                },
                TabStripItem::Standalone(2),
                TabStripItem::Standalone(3),
            ]
        );

        // 移除 a2 后，REQ-20261222-001 只剩 1 个成员，应自动退回独立页签。
        tabs.retain(|t| t != &a2);
        let items_after = plan_tab_strip(&tabs, req_map);
        assert_eq!(
            items_after,
            vec![
                TabStripItem::Standalone(0),
                TabStripItem::Standalone(1),
                TabStripItem::Standalone(2),
            ]
        );
    }

    /// 验证页签组短标题与颜色映射稳定且处理空标题回退。
    #[::core::prelude::v1::test]
    fn short_req_group_label_and_color_index() {
        assert_eq!(
            short_req_group_label("REQ-20261222-006", "工艺卡补选"),
            "#006 工艺卡补选"
        );
        assert_eq!(
            short_req_group_label("REQ-20261222-006", "   "),
            "REQ-20261222-006"
        );
        assert!(req_group_color_index("REQ-20261222-006") < 6);
        assert_eq!(
            req_group_color_index("REQ-20261222-006"),
            req_group_color_index("REQ-20261222-006")
        );
    }

    /// 验证刷新信号仓库提示能匹配主仓相对路径、工作树末段名与绝对路径。
    #[::core::prelude::v1::test]
    fn checkout_matches_hint_handles_rel_short_and_abs_paths() {
        let wt = test_checkout(".worktrees/REQ-20261222-001__demo/app", false);
        assert!(checkout_matches_hint(
            &wt,
            ".worktrees/REQ-20261222-001__demo/app"
        ));
        assert!(checkout_matches_hint(&wt, "app"));
        assert!(!checkout_matches_hint(&wt, "other-repo"));
        let primary = test_checkout("backend", true);
        assert!(checkout_matches_hint(&primary, "backend"));
        assert!(checkout_matches_hint(&primary, "backend/"));
    }

    /// 验证多仓并发 AI 提交说明任务的胶囊文案与状态流转隔离。
    #[::core::prelude::v1::test]
    fn ai_commit_jobs_track_concurrent_repos_and_labels() {
        let mut jobs = BTreeMap::new();
        assert_eq!(format_running_ai_commit_label(&jobs), None);

        jobs.insert(
            PathBuf::from("/tmp/repo-a/.git"),
            AiCommitJobState::Running {
                job_id: 1,
                repo_label: "repo-a".to_owned(),
                cancel: gitspace_workspace::CancelToken::new(),
                stream_preview: Arc::new(std::sync::Mutex::new(String::new())),
            },
        );
        assert_eq!(
            format_running_ai_commit_label(&jobs).as_deref(),
            Some("AI 生成提交说明 · repo-a")
        );

        jobs.insert(
            PathBuf::from("/tmp/repo-b/.git"),
            AiCommitJobState::Ready {
                agent_name: "demo".to_owned(),
                message: "feat: demo".to_owned(),
            },
        );
        // Ready 状态不计入正在运行个数。
        assert_eq!(
            format_running_ai_commit_label(&jobs).as_deref(),
            Some("AI 生成提交说明 · repo-a")
        );

        jobs.insert(
            PathBuf::from("/tmp/repo-c/.git"),
            AiCommitJobState::Running {
                job_id: 2,
                repo_label: "repo-c".to_owned(),
                cancel: gitspace_workspace::CancelToken::new(),
                stream_preview: Arc::new(std::sync::Mutex::new(String::new())),
            },
        );
        assert_eq!(
            format_running_ai_commit_label(&jobs).as_deref(),
            Some("AI 生成提交说明 (2 个仓库)")
        );
    }

    /// 验证工作树最新提交解析覆盖本地分支、未提交分支、游离提交与无头记录。
    #[::core::prelude::v1::test]
    fn resolve_worktree_tip_handles_branch_detached_and_unborn() {
        let sha_main = "1111111111111111111111111111111111111111";
        let sha_det = "2222222222222222222222222222222222222222";
        let oid_main = Oid::parse(sha_main);
        let oid_det = Oid::parse(sha_det);
        assert!(oid_main.is_some() && oid_det.is_some());
        let refs_list = vec![gitspace_domain::history::Reference {
            name: "refs/heads/main".to_owned(),
            oid: oid_main.clone().unwrap_or_else(Oid::uncommitted),
            commit: oid_main.clone(),
            upstream: None,
            symbolic: None,
            ahead_behind: None,
            upstream_gone: false,
        }];
        let branch_head = gitspace_domain::Head::Branch("main".to_owned());
        assert_eq!(
            refs::resolve_worktree_tip(Some(&branch_head), &refs_list),
            (oid_main, Some("refs/heads/main".to_owned()))
        );
        let unborn_head = gitspace_domain::Head::Branch("unborn".to_owned());
        assert_eq!(
            refs::resolve_worktree_tip(Some(&unborn_head), &refs_list),
            (None, Some("refs/heads/unborn".to_owned()))
        );
        let detached_head = gitspace_domain::Head::Detached(sha_det.to_owned());
        assert_eq!(
            refs::resolve_worktree_tip(Some(&detached_head), &refs_list),
            (oid_det, None)
        );
        assert_eq!(refs::resolve_worktree_tip(None, &refs_list), (None, None));
    }

    /// 验证当前历史查询范围判定覆盖全选、黑名单、白名单以及储藏/引用日志选择器。
    #[::core::prelude::v1::test]
    fn ref_included_in_query_handles_all_blacklist_whitelist_and_stash() {
        let co = test_checkout("repo-a", true);
        let oid =
            Oid::parse("3333333333333333333333333333333333333333").unwrap_or_else(Oid::uncommitted);
        let q_all = Query::new(co.clone());
        assert!(refs::ref_included_in_query("refs/heads/main", &q_all));
        assert!(!refs::ref_included_in_query("stash@{0}", &q_all));

        let mut q_black = Query::new(co.clone());
        q_black
            .excluded_ref_names
            .insert("refs/heads/tmp/".to_owned());
        q_black
            .excluded_ref_names
            .insert("refs/heads/old".to_owned());
        assert!(!refs::ref_included_in_query("refs/heads/tmp/a", &q_black));
        assert!(!refs::ref_included_in_query("refs/heads/old", &q_black));
        assert!(refs::ref_included_in_query("refs/heads/main", &q_black));
        assert!(!refs::ref_included_in_query("HEAD@{1}", &q_black));

        let mut q_white = Query::new(co);
        q_white.anchors.push(Anchor {
            name: "refs/heads/dev".to_owned(),
            oid: oid.clone(),
        });
        q_white.anchors.push(Anchor {
            name: "stash@{0}".to_owned(),
            oid,
        });
        assert!(refs::ref_included_in_query("refs/heads/dev", &q_white));
        assert!(!refs::ref_included_in_query("refs/heads/main", &q_white));
        assert!(refs::ref_included_in_query("stash@{0}", &q_white));
        assert!(!refs::ref_included_in_query("stash@{1}", &q_white));
    }

    /// 验证主仓键解析支持直匹配、工作树公共目录路径、同工作区非零 inode 及跨工作区隔离。
    #[::core::prelude::v1::test]
    fn resolve_primary_repo_rel_matches_path_inode_and_workspace_boundary() {
        let ws = gitspace_domain::WorkspaceKey::fresh();
        let other_ws = gitspace_domain::WorkspaceKey::fresh();
        let primary = CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws,
                common: gitspace_domain::DirectoryIdentity {
                    path: PathBuf::from("/tmp/ws-demo/repo-a/.git"),
                    inode: 42,
                    created: None,
                },
            },
            git_dir: PathBuf::from("/tmp/ws-demo/repo-a/.git"),
            relative_path: PathBuf::from("repo-a"),
        };
        let repos = [primary.clone()];

        // 主仓直匹配
        assert_eq!(resolve_primary_repo_rel(&repos, &primary), "repo-a");

        // 工作树按公共目录路径匹配（即便 inode 为 0）
        let mut wt_by_path = primary.clone();
        wt_by_path.git_dir = PathBuf::from("/tmp/ws-demo/repo-a/.git/worktrees/wt-a");
        wt_by_path.relative_path = PathBuf::from(".worktrees/REQ-001/wt-a");
        wt_by_path.repo.common.inode = 0;
        assert_eq!(resolve_primary_repo_rel(&repos, &wt_by_path), "repo-a");

        // 符号链接导致公共目录路径不同但同工作区非零 inode 一致
        let mut wt_by_inode = primary.clone();
        wt_by_inode.git_dir = PathBuf::from("/tmp/ws-link/repo-a/.git/worktrees/wt-b");
        wt_by_inode.relative_path = PathBuf::from(".worktrees/REQ-001/wt-b");
        wt_by_inode.repo.common.path = PathBuf::from("/tmp/ws-link/repo-a/.git");
        assert_eq!(resolve_primary_repo_rel(&repos, &wt_by_inode), "repo-a");

        // 跨工作区相同 inode 严禁串配，回退到自身相对路径
        let mut other_ws_co = wt_by_inode;
        other_ws_co.repo.workspace = other_ws;
        assert_eq!(
            resolve_primary_repo_rel(&repos, &other_ws_co),
            ".worktrees/REQ-001/wt-b"
        );

        // 未登记且路径与 inode 均不匹配时回退自身相对路径
        let unknown = CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws,
                common: gitspace_domain::DirectoryIdentity {
                    path: PathBuf::from("/tmp/ws-demo/repo-b/.git"),
                    inode: 99,
                    created: None,
                },
            },
            git_dir: PathBuf::from("/tmp/ws-demo/repo-b/.git"),
            relative_path: PathBuf::from("repo-b"),
        };
        assert_eq!(resolve_primary_repo_rel(&repos, &unknown), "repo-b");
    }
}
