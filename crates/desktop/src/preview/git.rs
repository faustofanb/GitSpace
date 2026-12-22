//! 单仓 Git。原生页面持有不可变快照，后台查询只使用已登记身份和完整对象。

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
        Change, Commit, ConflictView, GitAction, History, HistorySearch, Intent, Lane as GraphLane,
        LineOrigin, Oid, lanes,
    },
};
use gitspace_workspace::ActionPlan;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu};
use gpui_kit::component::spinner::Spinner;
pub(super) use refs::DEFAULT_REF_GROUPS;
use refs::{Navigator, TreeRow, tree_with_prefs};
use std::collections::BTreeMap;
use std::sync::Arc;
pub(super) use view::change_text;
use view::{FileEntry, Layout, build_file_tree};

const MAX_CACHED_REPO_TABS: usize = 6;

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

/// 预计算前 500 条拓扑行的最大泳道宽度。
fn compute_max_lane(graph: &[GraphLane]) -> usize {
    graph
        .iter()
        .take(500)
        .map(|l| l.node + 1)
        .max()
        .unwrap_or(1)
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
    /// 首屏只取最近一页完整拓扑。
    pub(super) fn new(checkout: CheckoutIdentity) -> Self {
        Self {
            checkout,
            anchors: vec![],
            pending_anchor_names: vec![],
            excluded_ref_names: BTreeSet::new(),
            limit: 200,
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
#[derive(Default)]
pub(super) struct Details {
    commit: Option<usize>,
    parent: usize,
    files: Vec<Change>,
    row: Option<usize>,
    patch: Patch,
    compare: Option<(Oid, Oid)>,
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
    graph: Vec<GraphLane>,
    tree: Vec<TreeRow>,
    authors: Arc<Vec<(String, usize)>>,
    max_lane: usize,
    badges: BTreeMap<Oid, Vec<String>>,
    detail: Details,
    mode: GitMode,
}

/// 仅在同一工作区的 Git 页面存活。重回页签时立即恢复缓存并异步核验实际检出。
struct SavedTab {
    query: Query,
    location: Location,
    search: Entity<InputState>,
    nav: Navigator,
    layout: Layout,
    author: Option<String>,
    compare_base: Option<Oid>,
    scroll: UniformListScrollHandle,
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
                        m.as_ref()
                            .is_some_and(|(id, _)| id == req_id)
                            .then_some(j)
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
    if co.git_dir == co.repo.common.path
        || commands::is_template_worktree_path(&co.relative_path)
    {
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AiCommitJobState {
    /// 正在后台异步调用第三方 AI Agent 生成提交说明。
    Running {
        /// 便于状态胶囊与通知展示的仓库短名。
        repo_label: String,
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

/// 根据正在后台运行中的 AI 提交说明任务生成顶部状态胶囊文案。
fn format_running_ai_commit_label(jobs: &BTreeMap<PathBuf, AiCommitJobState>) -> Option<String> {
    let mut running = jobs.values().filter_map(|st| match st {
        AiCommitJobState::Running { repo_label } => Some(repo_label.as_str()),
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

/// 「工作区变更」模式的筛选、折叠与多选状态。
pub(super) struct ChangesPaneState {
    pub(super) filter: Entity<InputState>,
    _filter_sub: Subscription,
    pub(super) folded_dirs: BTreeSet<String>,
    pub(super) selected: BTreeSet<usize>,
    pub(super) anchor: Option<usize>,
    pub(super) staged_folded: bool,
    pub(super) unstaged_folded: bool,
}

impl ChangesPaneState {
    /// 构建工作区变更子状态并持有过滤输入订阅。
    fn new(filter: Entity<InputState>, sub: Subscription) -> Self {
        Self {
            filter,
            _filter_sub: sub,
            folded_dirs: BTreeSet::new(),
            selected: BTreeSet::new(),
            anchor: None,
            staged_folded: false,
            unstaged_folded: false,
        }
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
    pub(super) search: Entity<InputState>,
    _search_sub: Subscription,
    pub(super) folded: BTreeSet<String>,
    pub(super) list_scroll: UniformListScrollHandle,
    pub(super) selected: Option<PathBuf>,
    pub(super) preview: Option<gitspace_workspace::RepoFilePreview>,
    pub(super) preview_scroll: UniformListScrollHandle,
    pub(in crate::preview::git) selection: diff_selection::PlainSelectionState,
    pub(super) loaded_oid: Option<Oid>,
    pub(super) loaded: bool,
    pub(super) origins: Vec<LineOrigin>,
    pub(super) annotate: bool,
}

impl RepoFilesState {
    /// 构建仓库文件浏览子状态并持有检索框订阅。
    fn new(search: Entity<InputState>, sub: Subscription) -> Self {
        Self {
            all: Arc::new(vec![]),
            filtered: vec![],
            search,
            _search_sub: sub,
            folded: BTreeSet::new(),
            list_scroll: UniformListScrollHandle::new(),
            selected: None,
            preview: None,
            preview_scroll: UniformListScrollHandle::new(),
            selection: diff_selection::PlainSelectionState::default(),
            loaded_oid: None,
            loaded: false,
            origins: vec![],
            annotate: false,
        }
    }

    /// 根据检索词过滤仓库全部文件列表。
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
    }

    /// 计算「仓库文件」树或平铺列表中的目标行下标并滚动到可见区域。
    pub(super) fn scroll_to_file(&self, target: &Path, file_tree_mode: bool) {
        let Some(idx) = self.filtered.iter().position(|p| p == target) else {
            return;
        };
        let row = if file_tree_mode {
            let synthetic: Vec<Change> = self
                .filtered
                .iter()
                .map(|path| Change {
                    side: Side::Working,
                    code: ' ',
                    path: path.clone(),
                    previous: None,
                })
                .collect();
            let entries = build_file_tree(&synthetic, &self.folded);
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
    pub(super) open: bool,
    pub(super) scope_all: bool,
}

impl AnnotationPaneState {
    /// 构建批注侧栏状态。
    fn new(items: Vec<gitspace_workspace::GitLineAnnotation>, open: bool, scope_all: bool) -> Self {
        Self {
            items,
            open,
            scope_all,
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
        }
    }

    /// 关闭参数抽屉并清空目标提交。
    pub(super) fn close(&mut self) {
        self.open = false;
        self.target = None;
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
    tree: Vec<TreeRow>,
    nav: Navigator,
    layout: Layout,
    badges: BTreeMap<Oid, Vec<String>>,
    authors: Arc<Vec<(String, usize)>>,
    max_lane: usize,
    author: Option<String>,
    compare_base: Option<Oid>,
    file_tree_mode: bool,
    graph: Vec<GraphLane>,
    mode: GitMode,
    search: Entity<InputState>,
    detail: Details,
    scroll: UniformListScrollHandle,
    commit_msg: Entity<TextareaState>,
    commit_amend: bool,
    changes_filter: Entity<InputState>,
    changes_folded_dirs: BTreeSet<String>,
    staged_folded: bool,
    unstaged_folded: bool,
    term: TermDrawerState,
    selected_req_id: Option<String>,
    annotations: AnnotationPaneState,
}

/// 前台视图。筛选不修改图的拓扑关系。
pub(super) struct GitPage {
    pub(super) query: Query,
    tabs: Vec<CheckoutIdentity>,
    inactive: Vec<SavedTab>,
    /// 当前被折叠的同需求页签组集合（以需求编号为键）。
    pub(super) collapsed_tab_groups: BTreeSet<String>,
    pub(super) snapshot: Arc<History>,
    tree: Vec<TreeRow>,
    nav: Navigator,
    pub(super) layout: Layout,
    badges: BTreeMap<Oid, Vec<String>>,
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
}

impl GitPage {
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

    /// 从提交引用集合构建提交徽标映射。
    fn build_badges(snapshot: &History, anchors: &[Anchor]) -> BTreeMap<Oid, Vec<String>> {
        let mut badges = BTreeMap::<Oid, Vec<String>>::new();
        let names = anchors
            .iter()
            .map(|a| a.name.as_str())
            .collect::<BTreeSet<_>>();
        for r in &snapshot.refs {
            if (names.is_empty() || names.contains(r.name.as_str()))
                && let Some(id) = &r.commit
                && r.symbolic.is_none()
            {
                badges.entry(id.clone()).or_default().push(r.short().into());
            }
        }
        badges
    }

    /// 同检出刷新或切仓都不继承正在填写的操作及已弹出的核对。
    fn save_tab(self) -> SavedTab {
        let location = self.location();
        let cached = Some(CachedRepo {
            snapshot: self.snapshot,
            graph: self.graph,
            tree: self.tree,
            authors: self.authors,
            max_lane: self.max_lane,
            badges: self.badges,
            detail: self.detail,
            mode: self.mode,
        });
        SavedTab {
            location,
            query: self.query,
            search: self.search,
            nav: self.nav,
            layout: self.layout,
            author: self.author,
            compare_base: self.compare_base,
            scroll: self.scroll,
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

    /// 明示检出身份、分支和 HEAD。
    #[allow(dead_code)]
    pub(super) fn title(&self) -> String {
        self.title_with_root(None)
    }

    /// 领先数只代表本地跟踪引用。
    pub(super) fn status(&self) -> String {
        let h = &self.snapshot;
        let up = h.status.upstream.as_deref().unwrap_or("无上游");
        let diff = h
            .status
            .ahead_behind
            .map_or(String::new(), |(a, b)| format!(" · 领先 {a}   落后 {b}"));
        let operation = h
            .status
            .operation
            .as_ref()
            .map_or(String::new(), |op| format!(" · {op}中"));
        format!(
            "本地跟踪 {up}{diff}{operation} · {} 条变更 · 已载入 {} 个提交 · {}",
            h.status.changes.len(),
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

    /// 搜索主题、作者和完整对象，隐藏中间节点时不画错误连线。
    fn filter(&mut self, cx: &App) {
        let q = self.search.read(cx).value().trim().to_lowercase();
        let explicit = self.search_request(cx).is_some();
        self.visible =
            self.snapshot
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
                            names.iter().any(|s| s.to_lowercase().contains(&q))
                        })
                })
                .map(|(i, _)| i)
                .collect();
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
    Loaded {
        query: Box<Query>,
        snapshot: Arc<History>,
        graph: Vec<GraphLane>,
        tree: Vec<TreeRow>,
        authors: Arc<Vec<(String, usize)>>,
        max_lane: usize,
        location: Option<Location>,
        annotations: Vec<gitspace_workspace::GitLineAnnotation>,
        silent: bool,
        locate: Option<LocateHint>,
    },
    /// 游离提交不在可加载历史范围内时的非破坏性提示。
    LocateMissed(String),
    MoreCommits {
        checkout: CheckoutIdentity,
        anchors: Vec<Anchor>,
        snapshot: Arc<History>,
        graph: Vec<GraphLane>,
        authors: Arc<Vec<(String, usize)>>,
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
    },
    WorktreeResolved(CheckoutIdentity),
    Patch {
        checkout: CheckoutIdentity,
        change: Change,
        row: usize,
        patch: Box<Patch>,
        cacheable: bool,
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
    Found(HistorySearch, String, BTreeSet<Oid>),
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
    Executed(Result<String, String>),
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

    /// 构造带持久化分支显隐筛选状态的初始查询（合并工作区默认规则与仓库级显隐配置）。
    pub(super) fn query_for_checkout(&self, checkout: CheckoutIdentity) -> Query {
        let mut q = Query::new(checkout);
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
        w: &mut Window,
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
        self.rebuild_ref_tree(w, cx);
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
                    && x.target
                        .as_ref()
                        .is_some_and(|a| !gitspace_workspace::ref_matches_exclusion(&a.name, &trial))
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
            self.ui_state.git_ref_hidden_refs.retain(|_, v| !v.is_empty());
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
            q.limit = 200;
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
        self.ui_state.git_ref_hidden_refs.retain(|_, v| !v.is_empty());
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
            q.limit = 200;
            self.open_git_with_silence(q.for_refresh(), silent, w, cx);
        }
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: "已清空工作区默认隐藏规则".into(),
            message: "各仓库可重新按需隐藏或继承。".into(),
            action: spatial::NotifyAction::None,
        });
    }

    /// 首次进入 Git 视图时优先恢复本区上次聚焦且仍登记的检出，否则弹出选仓列表。
    pub(super) fn restore_or_pick_git(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(target_rel) = self.ui_state.git_active.clone()
            && let Some(profile) = &self.session.profile
            && let Some(co) = profile
                .repositories
                .iter()
                .find(|r| r.relative_path.to_str() == Some(target_rel.as_str()))
                .cloned()
        {
            self.open_git(self.query_for_checkout(co), w, cx);
            return;
        }
        self.pick_checkout(w, cx);
    }

    /// 初次进入有多个仓时先选仓，离线仓不能妨碍打开其他已登记仓。
    pub(super) fn pick_checkout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        let primaries = profile.repositories.clone();
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitRepo,
            "核对受管检出",
            Some(format!("choices:{}", profile.workspace.key.0)),
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let mut items = vec![];
                for primary in primaries {
                    items.push(primary.clone());
                    if let Ok(scope) = reader.managed(&primary) {
                        items.extend(scope.into_iter().map(|b| b.checkout))
                    }
                }
                Ok(Response::Choices(items).outcome())
            },
        );
    }

    /// 选择范围限原窗口内可用的登记和受管挂载。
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
        w.open_dialog(cx, move |dialog, _, cx| {
            let mut list = v_flex()
                .id("pick-checkout")
                .max_h(px(410.))
                .overflow_y_scroll();
            for (i, item) in checkouts.iter().enumerate() {
                let chosen = item.clone();
                let owner = owner.clone();
                let display = match &ws_root {
                    Some(root) => super::format_repo_display(root, &item.relative_path),
                    None => item.relative_path.display().to_string(),
                };
                list = list.child(
                    shell::row(("pick", i), false, false, cx)
                        .child(shell::icon("git-branch"))
                        .child(shell::text(("path", i), display))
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
            dialog.title("选择已登记的检出位置").child(list)
        });
    }

    /// 收起后台页签不操作仓库。重新进入显式保留多分支选择，过期引用允许关闭后重新选仓。
    fn close_git_tab(&mut self, co: &CheckoutIdentity, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && &p.query.checkout != co
        {
            p.inactive.retain(|t| &t.query.checkout != co);
            p.tabs.retain(|t| t != co);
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
                .filter(|tab| **tab != active)
                .filter(|tab| {
                    let head = Self::head_for_tab(p, tab);
                    resolve_req_for_checkout(board, tab, head)
                        .is_some_and(|(id, _)| id == req_id)
                })
                .cloned()
                .collect();
            if to_close.is_empty() {
                return;
            }
            p.inactive
                .retain(|t| !to_close.iter().any(|c| c == &t.query.checkout));
            p.tabs.retain(|t| !to_close.iter().any(|c| c == t));
            p.collapsed_tab_groups.remove(req_id);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 解析指定检出页签的已知 HEAD（优先当前快照，其次后台缓存快照）。
    fn head_for_tab<'a>(p: &'a GitPage, co: &CheckoutIdentity) -> Option<&'a gitspace_domain::Head> {
        if co == &p.query.checkout {
            Some(&p.snapshot.head)
        } else {
            p.inactive
                .iter()
                .find(|t| &t.query.checkout == co)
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
        &self,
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
        changes.staged_folded = init.staged_folded;
        changes.unstaged_folded = init.unstaged_folded;
        let repo_files_search =
            cx.new(|cx| InputState::new(w, cx).placeholder("搜索仓库文件路径…"));
        let repo_files_sub = self.subscribe_repo_files_search(&repo_files_search, cx);
        let diff_find_input =
            cx.new(|cx| InputState::new(w, cx).placeholder("在差异内容中查找…"));
        let diff_find_sub = self.subscribe_diff_find(&diff_find_input, cx);
        GitPage {
            query: init.query,
            tabs: init.tabs,
            inactive: init.inactive,
            collapsed_tab_groups: init.collapsed_tab_groups,
            snapshot: init.snapshot,
            tree: init.tree,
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
            focused_ref_key: None,
            graph: init.graph,
            mode: init.mode,
            search: init.search,
            _events: events,
            visible: vec![],
            detail: init.detail,
            scroll: init.scroll,
            files_scroll: UniformListScrollHandle::new(),
            patch_scroll: UniformListScrollHandle::new(),
            commit_msg: init.commit_msg,
            commit_amend: init.commit_amend,
            file_history: None,
            quick_cmds: vec![],
            selected_req_id: init.selected_req_id,
            action_modal: ActionModalState::new(action_kind, parameter),
            changes,
            repo_files: RepoFilesState::new(repo_files_search, repo_files_sub),
            diff_find: DiffFindState::new(diff_find_input, diff_find_sub),
            term: init.term,
            annotations: init.annotations,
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

    /// 切回检出时优先回填后台已完成的 AI 提交说明，其次恢复之前保存的草稿。
    fn restore_or_apply_commit_draft(
        &mut self,
        co: &CheckoutIdentity,
        msg: &Entity<TextareaState>,
        amend: &mut bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.commit_hub.jobs.get(&co.git_dir).cloned() {
            Some(AiCommitJobState::Ready {
                agent_name,
                message,
            }) => {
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
            Some(AiCommitJobState::Failed(err)) => {
                self.commit_hub.jobs.remove(&co.git_dir);
                self.error = Some(format!("AI 生成失败 · {err}"));
            }
            Some(AiCommitJobState::Running { .. }) | None => {}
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
            && let Some(pos) = page
                .inactive
                .iter()
                .position(|t| t.query.checkout == query.checkout && t.cached.is_some())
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
                if !tabs.contains(&query.checkout) {
                    insert_tab_grouped(&mut tabs, query.checkout.clone(), req_of);
                }
                let badges = cached.badges;
                let commit_msg = cx.new(|cx| {
                    TextareaState::new(w, cx)
                        .rows(5)
                        .placeholder("输入提交说明（首行为标题，空一行后可写多行正文）")
                });
                let changes_filter =
                    cx.new(|cx| InputState::new(w, cx).placeholder("过滤变更文件…"));
                let pending_bg = self.pending_bg_run.take();
                let active_bg_run = pending_bg
                    .filter(|id| self.bg_run_by_id(*id).is_some())
                    .or_else(|| self.latest_bg_for_checkout(&query.checkout).map(|r| r.id));
                let term_open = pending_bg.is_some()
                    || active_bg_run
                        .and_then(|id| self.bg_run_by_id(id))
                        .is_some_and(|r| r.is_running());
                let mut next = self.assemble_git_page(
                    GitPageInit {
                        query: target.query.clone(),
                        tabs,
                        inactive,
                        collapsed_tab_groups,
                        snapshot: cached.snapshot,
                        tree: cached.tree,
                        nav: target.nav,
                        layout: target.layout,
                        badges,
                        authors: cached.authors,
                        max_lane: cached.max_lane,
                        author: target.author,
                        compare_base: target.compare_base,
                        file_tree_mode: self.ui_state.git_file_tree,
                        graph: cached.graph,
                        mode: cached.mode,
                        search: target.search,
                        detail: cached.detail,
                        scroll: target.scroll,
                        commit_msg,
                        commit_amend: false,
                        changes_filter,
                        changes_folded_dirs: BTreeSet::new(),
                        staged_folded: false,
                        unstaged_folded: false,
                        term: TermDrawerState {
                            open: term_open,
                            expanded: false,
                            active_bg_run,
                            history: vec![],
                        },
                        selected_req_id: None,
                        annotations: AnnotationPaneState::new(vec![], false, false),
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
                self.git = Some(next);
                self.publish_git_projection(&snap_for_bus);
                self.persist_ui_state(cx);
                cx.notify();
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
                // 切入「工作区变更」后立即静默重扫磁盘，避免展示外部修改前的陈旧快照。
                self.refresh_active_git_background(w, cx);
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

    /// 静默刷新当前激活 Git 检出，保留未提交草稿、筛选条件与当前所处模式。
    pub(super) fn refresh_active_git_background(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab_active || self.busy() || w.has_active_dialog(cx) {
            return;
        }
        let Some(q) = self.git.as_ref().map(|p| p.query.for_refresh()) else {
            return;
        };
        self.watch.last_git_auto_refresh = Some(std::time::Instant::now());
        self.git_cache.clear_checkout(&q.checkout);
        self.open_git_with_silence(q, true, w, cx);
    }

    /// 使匹配提示（或全部）的后台非激活 Git 页签缓存失效，确保切换回去时拉取最新实况。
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
                self.git_cache.clear_checkout(&slot.query.checkout);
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
        self.tasks.cancel_lane(Lane::GitPageMore);
        self.tasks.cancel_lane(Lane::GitCommit);
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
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
                let graph = lanes(&h.commits);
                let max_lane = compute_max_lane(&graph);
                let authors = compute_authors(&h.commits);
                let (records, annotations) =
                    gitspace_workspace::facade::load_checkout_records_and_annotations(
                        &db,
                        &reader,
                        &h.checkout,
                        ws_key,
                    )?;
                let refs = tree_with_prefs(&h, records, &ref_prefs);
                Ok(Response::Loaded {
                    query: Box::new(query),
                    snapshot: Arc::new(h),
                    graph,
                    tree: refs,
                    authors,
                    max_lane,
                    location: prev,
                    annotations,
                    silent,
                    locate: None,
                }
                .outcome())
            },
        );
    }

    /// 增量分页加载下一批 200 条拓扑提交，避免重复读取引用、状态与已加载提交。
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
        let tips = p.query.tips();
        let skip = h.commits.len();
        let page_size = self.ui_state.git_page_size.clamp(50, 1000);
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
                        let mut next = (*h).clone();
                        let seen: BTreeSet<Oid> =
                            next.commits.iter().map(|c| c.oid.clone()).collect();
                        for commit in more {
                            if !seen.contains(&commit.oid) {
                                next.commits.push(commit);
                            }
                        }
                        next.has_more = has_more && next.commits.len() < 10_000;
                        let graph = lanes(&next.commits);
                        let max_lane = compute_max_lane(&graph);
                        let authors = compute_authors(&next.commits);
                        Ok(Response::MoreCommits {
                            checkout,
                            anchors,
                            snapshot: Arc::new(next),
                            graph,
                            authors,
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
            Response::Loaded {
                query,
                snapshot,
                graph,
                tree,
                authors,
                max_lane,
                location,
                annotations,
                silent,
                locate,
            } => {
                let query = *query;
                struct PreservedCheckoutUi {
                    mode: GitMode,
                    location: Location,
                    commit_msg: Entity<TextareaState>,
                    commit_amend: bool,
                    changes_filter: Entity<InputState>,
                    changes_folded_dirs: BTreeSet<String>,
                    staged_folded: bool,
                    unstaged_folded: bool,
                    selected_req_id: Option<String>,
                    annotations_open: bool,
                    annotations_scope_all: bool,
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
                                    TextareaState::new(w, cx)
                                        .rows(5)
                                        .placeholder("输入提交说明（首行为标题，空一行后可写多行正文）")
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
                        prev_live = Some(PreservedCheckoutUi {
                            mode: page.mode,
                            location: page.location(),
                            commit_msg: keep_msg,
                            commit_amend: keep_amend,
                            changes_filter: page.changes.filter.clone(),
                            changes_folded_dirs: std::mem::take(&mut page.changes.folded_dirs),
                            staged_folded: page.changes.staged_folded,
                            unstaged_folded: page.changes.unstaged_folded,
                            selected_req_id: page.selected_req_id.clone(),
                            annotations_open: page.annotations.open,
                            annotations_scope_all: page.annotations.scope_all,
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
                if let Some(req_id) = req_of(&query.checkout) {
                    collapsed_tab_groups.remove(&req_id);
                }
                if !self.ui_state.git_reuse_tab
                    || !tabs
                        .iter()
                        .any(|co| Self::same_checkout(co, &query.checkout))
                {
                    insert_tab_grouped(&mut tabs, query.checkout.clone(), req_of);
                }
                let old = inactive
                    .iter()
                    .position(|t| {
                        if self.ui_state.git_reuse_tab {
                            Self::same_checkout(&t.query.checkout, &query.checkout)
                        } else {
                            t.query.checkout == query.checkout
                        }
                    })
                    .map(|i| inactive.remove(i));
                let ui = self.ui_state.clone();
                let (search, scroll, mut nav, layout, author, compare_base) = if let Some(p) = old {
                    let scroll = if p.query.filter_identity() == query.filter_identity() {
                        p.scroll
                    } else {
                        UniformListScrollHandle::new()
                    };
                    (p.search, scroll, p.nav, p.layout, p.author, p.compare_base)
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
                    staged_folded,
                    unstaged_folded,
                    selected_req_id,
                    annotations_open,
                    annotations_scope_all,
                ) = if let Some(keep) = prev_live {
                    (
                        Some(keep.mode),
                        Some(keep.location),
                        keep.commit_msg,
                        keep.commit_amend,
                        keep.changes_filter,
                        keep.changes_folded_dirs,
                        keep.staged_folded,
                        keep.unstaged_folded,
                        keep.selected_req_id,
                        keep.annotations_open,
                        keep.annotations_scope_all,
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
                        false,
                        false,
                        None,
                        false,
                        false,
                    )
                };
                let effective_loc = if silent {
                    live_location.or(location)
                } else {
                    location
                };
                let mode = if silent {
                    live_mode.or_else(|| effective_loc.as_ref().map(|p| p.mode))
                } else {
                    effective_loc.as_ref().map(|p| p.mode)
                }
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
                        snapshot,
                        tree,
                        nav,
                        layout,
                        badges,
                        authors,
                        max_lane,
                        author,
                        compare_base,
                        file_tree_mode: ui.git_file_tree,
                        graph,
                        mode,
                        search,
                        detail: Details::default(),
                        scroll,
                        commit_msg,
                        commit_amend,
                        changes_filter,
                        changes_folded_dirs,
                        staged_folded,
                        unstaged_folded,
                        term: TermDrawerState {
                            open: term_open,
                            expanded: false,
                            active_bg_run,
                            history: term_history,
                        },
                        selected_req_id,
                        annotations: AnnotationPaneState::new(
                            annotations,
                            annotations_open,
                            annotations_scope_all,
                        ),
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
                self.git = Some(page);
                self.publish_git_projection(&snap_for_bus);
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
                snapshot,
                graph,
                authors,
                max_lane,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.query.anchors == anchors
                {
                    p.badges = GitPage::build_badges(&snapshot, &anchors);
                    p.snapshot = snapshot;
                    p.graph = graph;
                    p.authors = authors;
                    p.max_lane = max_lane;
                    p.page_error = None;
                    p.filter(cx);
                    let snap_for_bus = p.snapshot.clone();
                    self.publish_git_projection(&snap_for_bus);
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
                files,
                mode,
            } => {
                if let Some((left, right)) = &compare {
                    self.git_cache.insert_files(
                        FilesKey::Compare {
                            checkout: checkout.clone(),
                            left: left.clone(),
                            right: right.clone(),
                        },
                        files.clone(),
                    );
                } else if let Some(oid) = &commit_oid {
                    self.git_cache.insert_files(
                        FilesKey::Commit {
                            checkout: checkout.clone(),
                            oid: oid.clone(),
                            parent,
                        },
                        files.clone(),
                    );
                }
                let first_match = if let Some(p) = &mut self.git {
                    if p.query.checkout != checkout {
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
                    p.detail.files = (*files).clone();
                    p.detail.row = (!p.detail.files.is_empty()).then_some(0);
                    p.detail.patch = Patch::default();
                    if p.detail.row.is_none() {
                        p.layout.focus_diff = false;
                    }
                    p.files_scroll = UniformListScrollHandle::new();
                    p.patch_scroll = UniformListScrollHandle::new();
                    (!p.detail.files.is_empty()).then_some(0)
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
            } => {
                if cacheable {
                    self.git_cache
                        .insert_patch(&checkout, &change, (*patch).to_cached());
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.detail.files.get(row) == Some(&change)
                {
                    p.detail.row = Some(row);
                    p.detail.patch = *patch;
                    p.patch_scroll = UniformListScrollHandle::new();
                    p.recompute_diff_find(cx);
                    p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    self.focus_if_active(w, cx);
                }
            }
            Response::Found(mode, term, ids) => {
                if let Some(p) = &mut self.git
                    && p.search_request(cx) == Some((mode, term))
                {
                    p.found = Some(ids);
                    p.filter(cx);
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
                        checkout.clone(),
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
                    self.git_cache.insert_origins(
                        checkout.clone(),
                        id,
                        path.clone(),
                        origins.clone(),
                    );
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.repo_files.selected.as_ref() == Some(&path)
                {
                    p.repo_files.origins = (*origins).clone();
                    p.repo_files.annotate = true;
                }
            }
            Response::FileHistory {
                checkout,
                path,
                commits,
            } => {
                let first_ready = !commits.is_empty();
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && let Some(fh) = &mut p.file_history
                    && fh.path == path
                {
                    fh.commits = commits;
                    fh.loading = false;
                    fh.selected = first_ready.then_some(0);
                }
                if first_ready {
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
                } else {
                    files.iter().position(|c| c.path == target_path).or(Some(0))
                };
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.file_history.is_some()
                {
                    p.detail.files = files;
                    p.detail.row = selected_row;
                    p.detail.patch = Patch::default();
                }
                if let Some(row) = selected_row {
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
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.repo_files.selected.as_ref() == Some(&path)
                {
                    p.repo_files.preview = Some(preview);
                    p.repo_files.selection.clear();
                    p.repo_files
                        .preview_scroll
                        .scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Response::CopiedText { text, receipt } => {
                self.copy_with_receipt(text, receipt, cx);
            }
            Response::WorktreeResolved(checkout) => {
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
                self.receipt = Some(message);
                let mut reload_row = None;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    Arc::make_mut(&mut p.snapshot).status = status;
                    if p.mode == GitMode::Changes {
                        let prev_row = p.detail.row;
                        let prev_change = prev_row.and_then(|i| p.detail.files.get(i)).cloned();
                        p.detail.files = p.snapshot.status.changes.clone();
                        p.changes.reset_selection();
                        if p.detail.files.is_empty() {
                            p.detail.row = None;
                            p.detail.patch = Patch::default();
                        } else if let Some(prev) = &prev_change
                            && let Some(idx) = p.detail.files.iter().position(|c| c == prev)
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
                            let same_side_near = target_staged.and_then(|want_staged| {
                                let base = prev_row.unwrap_or(0);
                                let candidates: Vec<usize> = p
                                    .detail
                                    .files
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, c)| (c.side == Side::Index) == want_staged)
                                    .map(|(idx, _)| idx)
                                    .collect();
                                candidates
                                    .iter()
                                    .copied()
                                    .find(|&idx| idx >= base)
                                    .or_else(|| candidates.last().copied())
                            });
                            let same_path = prev_change.as_ref().and_then(|prev| {
                                p.detail.files.iter().position(|c| c.path == prev.path)
                            });
                            let next_idx = same_side_near.or(same_path).unwrap_or(0);
                            p.detail.row = Some(next_idx);
                            reload_row = Some(next_idx);
                        }
                    }
                    cx.notify();
                }
                if let Some(row) = reload_row {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::Executed(result) => {
                if let Some(page) = &self.git {
                    let query = page.query.for_refresh();
                    self.git_cache.clear_checkout(&query.checkout);
                    self.open_git(query, w, cx);
                }
                match result {
                    Ok(msg) => self.receipt = Some(msg),
                    Err(err) => self.error = Some(err),
                }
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
                Ok(Response::Found(mode, term, matches).outcome())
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
        p.detail.files.clear();
        p.detail.row = None;
        p.detail.patch = Patch::default();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let cache_key = FilesKey::Compare {
            checkout: checkout.clone(),
            left: left.clone(),
            right: right.clone(),
        };
        if let Some(files) = self.git_cache.get_files(&cache_key) {
            self.show_git(
                Response::CommitFiles {
                    checkout,
                    commit: index,
                    commit_oid: Some(right.clone()),
                    parent: 0,
                    compare: Some((left, right)),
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
        p.detail.row = None;
        p.detail.patch = Patch::default();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let Some(idx) = commit else {
            // 变更模式直接复用状态快照，零 Git 调用。
            let files = h.status.changes.clone();
            let row = restore_file
                .as_ref()
                .and_then(|f| files.iter().position(|x| x == f))
                .or_else(|| (!files.is_empty()).then_some(0));
            p.detail.files = files;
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
            checkout: checkout.clone(),
            oid: oid.clone(),
            parent,
        };
        if let Some(files) = self.git_cache.get_files(&cache_key) {
            let row = restore_file
                .as_ref()
                .and_then(|f| files.iter().position(|x| x == f))
                .or_else(|| (!files.is_empty()).then_some(0));
            p.detail.files = (*files).clone();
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
        p.detail.files.clear();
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
        p.detail.row = Some(row);
        p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.tasks.cancel_lane(Lane::GitBlame);
        if matches!(change.side, Side::Commit { .. })
            && let Some(cached) = self.git_cache.get_patch(&checkout, &change)
        {
            p.detail.patch = Patch::from_cached(cached);
            p.patch_scroll = UniformListScrollHandle::new();
            p.recompute_diff_find(cx);
            self.focus_if_active(w, cx);
            cx.notify();
            return;
        }
        let snapshot = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        let cacheable = matches!(change.side, Side::Commit { .. });
        let dedup = Some(format!(
            "patch:{}:{}:{:?}:{:?}",
            checkout.git_dir.display(),
            change.path.display(),
            change.side,
            conflict
        ));
        cx.notify();
        self.run_read(
            Lane::GitDiff,
            "读取文件差异",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let patch = Patch::read_pair(&reader, &snapshot, &change, conflict);
                Ok(Response::Patch {
                    checkout,
                    change,
                    row,
                    patch: Box::new(patch),
                    cacheable,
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
            Lane::GitRepo,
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
        p.mode = GitMode::Files;
        p.repo_files.selected = Some(path.clone());
        p.repo_files.preview = None;
        p.repo_files.selection.clear();
        p.repo_files.origins.clear();
        p.repo_files.annotate = false;
        let checkout = p.query.checkout.clone();
        let oid = p.repo_files.loaded_oid.clone();
        let catalog = self.session.catalog.clone();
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
                Ok(Response::RepoFilePreview {
                    checkout,
                    path,
                    preview,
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
        w: &mut Window,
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
        self.rebuild_ref_tree(w, cx);
    }

    /// 相对移动左侧分组。
    pub(super) fn move_ref_section(
        &mut self,
        key: &str,
        delta: isize,
        w: &mut Window,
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
            self.rebuild_ref_tree(w, cx);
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
        let focus_key = (!row_key.is_empty()).then_some(row_key);
        let short_oid = target_oid.short().to_owned();
        cx.notify();
        self.run_read(
            Lane::GitRepo,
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
                    let graph = lanes(&h.commits);
                    let max_lane = compute_max_lane(&graph);
                    let authors = compute_authors(&h.commits);
                    let (records, annotations) =
                        gitspace_workspace::facade::load_checkout_records_and_annotations(
                            &db,
                            &reader,
                            &h.checkout,
                            ws_key,
                        )?;
                    let tree = tree_with_prefs(&h, records, &ref_prefs);
                    Ok(Response::Loaded {
                        query: Box::new(query),
                        snapshot: Arc::new(h),
                        graph,
                        tree,
                        authors,
                        max_lane,
                        location: Some(Location {
                            mode: GitMode::History,
                            commit: Some(commit_oid),
                            parent: 0,
                            file: None,
                        }),
                        annotations,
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
                    let mut q = Query::new(base_query.checkout.clone());
                    let mut effective_oid = target_oid.clone();
                    if a.name.starts_with("refs/") {
                        let resolved =
                            reader.resolve_ref_anchors(&q.checkout, std::slice::from_ref(&a.name))?;
                        if let Some((name, oid)) = resolved.into_iter().next() {
                            effective_oid = oid.clone();
                            a = Anchor { name, oid };
                        }
                    }
                    q.anchors = vec![a];
                    q.limit = 200;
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

    /// 按工作区最新的左侧分组排序、显隐配置立即重建引用树。
    pub(super) fn rebuild_ref_tree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let h = p.snapshot.clone();
        let query = p.query.clone();
        let location = p.location();
        let prefs = self.ui_state.clone();
        let catalog = self.session.catalog.clone();
        let graph = p.graph.clone();
        let max_lane = p.max_lane;
        let authors = p.authors.clone();
        let annotations = p.annotations.items.clone();
        self.run_read(
            Lane::GitRepo,
            "更新左侧分栏",
            None,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let records = reader.action_records(&h.checkout)?;
                let refs = tree_with_prefs(&h, records, &prefs);
                Ok(Response::Loaded {
                    query: Box::new(query),
                    graph,
                    max_lane,
                    authors,
                    snapshot: h,
                    tree: refs,
                    location: Some(location),
                    annotations,
                    silent: true,
                    locate: None,
                }
                .outcome())
            },
        );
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
                            if p.repo_files.selection.select_all(&lines) {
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
            self.change_index(false, w, cx);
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
        let (current, len) = match p.mode {
            GitMode::History => (
                p.visible.iter().position(|i| Some(*i) == p.detail.commit),
                p.visible.len(),
            ),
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
            GitMode::History => self.git_detail(Some(p.visible[next]), 0, w, cx),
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
            p.repo_files.origins = (*cached).clone();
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
        p.detail.files.clear();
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

    /// 只传送已选对象和参数。预览核验后不隐式执行任何动作。
    fn preview_action(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let h = p.snapshot.clone();
        let q = p.query.clone();
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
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
        self.run("复核引用和权限", None, w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let plan = reader.prepare_action_tips_with_options(
                h,
                q.tips(),
                q.limit,
                intent,
                fetch_scope,
                pull_strategy,
            )?;
            Ok(Response::Impact(Box::new(plan)).outcome())
        });
    }

    /// 原计划消费一次，成功、失败均刷新真实引用，不再沿用旧 Reflog 选择。
    fn run_action(&mut self, plan: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.session.catalog.clone();
        let action = plan.preview().intent.action;
        let index_only = matches!(
            action,
            GitAction::Stage | GitAction::Unstage | GitAction::StageAll | GitAction::UnstageAll
        );
        let checkout = self.git.as_ref().map(|p| p.query.checkout.clone());
        let affected_path = matches!(action, GitAction::Stage | GitAction::Unstage)
            .then(|| PathBuf::from(plan.preview().intent.parameter.clone()));
        let was_staged = match action {
            GitAction::Stage | GitAction::StageAll => Some(true),
            GitAction::Unstage | GitAction::UnstageAll => Some(false),
            _ => None,
        };
        self.run("持锁复核并执行 Git", None, w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            match reader.execute_action(&plan) {
                Ok(msg) => {
                    if index_only
                        && let Some(co) = checkout
                        && let Ok(status) = reader.read_checkout_status(&co)
                    {
                        return Ok(Response::StatusRefreshed {
                            checkout: co,
                            status,
                            message: msg,
                            affected_path,
                            was_staged,
                        }
                        .outcome());
                    }
                    Ok(Response::Executed(Ok(msg)).outcome())
                }
                Err(e) => Ok(Response::Executed(Err(e.to_string())).outcome()),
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
        self.run("丢弃未提交变更并拉取", None, w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            match reader.discard_all_and_pull_with_options(
                &co,
                &remote,
                &tips,
                limit,
                fetch_scope,
                pull_strategy,
            ) {
                Ok(msg) => Ok(Response::Executed(Ok(msg)).outcome()),
                Err(e) => Ok(Response::Executed(Err(e.to_string())).outcome()),
            }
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
        self.run(label, None, w, cx, move |db| {
            LocalWorkspace::new(db, catalog).resolve_conflict_side(&co, &path, side)?;
            Ok(Response::Executed(Ok(format!(
                "已按{}处理并暂存 {}",
                if side == "ours" {
                    "当前侧"
                } else {
                    "对方侧"
                },
                path.display()
            )))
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
        self.run(label, None, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .control_git_operation(&co, action, Some(&toolchain))
                .map_err(|e| e.to_string());
            Ok(Response::Executed(res).outcome())
        });
    }

    /// 打开手工三方冲突编辑器对话框，实时检查残留冲突标记。
    pub(super) fn open_conflict_editor(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        let initial = match reader.read_conflict_file(&co, &path) {
            Ok(text) => text,
            Err(e) => {
                self.error = Some(format!("读取冲突文件失败 · {e}"));
                cx.notify();
                return;
            }
        };
        let editor = cx.new(|cx| {
            gpui_kit::component::input::EditorState::new(w, cx)
                .line_number(true)
                .default_value(initial)
        });
        let title = format!("编辑冲突文件 · {}", path.display());
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let live_text = editor.read(cx).value().to_string();
            let remaining = count_conflict_blocks(&live_text);
            let has_any = has_conflict_markers(&live_text);
            let ed_ours = editor.clone();
            let ed_theirs = editor.clone();
            let ed_both = editor.clone();
            let ed_next = editor.clone();
            let ed_save = editor.clone();
            let ed_mark = editor.clone();
            let o1 = owner.clone();
            let o2 = owner.clone();
            let p1 = path.clone();
            let p2 = path.clone();
            let co1 = co.clone();
            let co2 = co.clone();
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
                        .disabled(remaining == 0)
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
                        .disabled(remaining == 0)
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
                        .disabled(remaining == 0)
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
            dialog
                .w(px(820.))
                .title(title.clone())
                .child(toolbar)
                .child(gpui_kit::component::input::Editor::new(&editor).h(px(420.)))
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
                                .label("仅保存文件")
                                .on_click(move |_, w, cx| {
                                    let text = ed_save.read(cx).value().to_string();
                                    w.close_dialog(cx);
                                    let p1 = p1.clone();
                                    let co1 = co1.clone();
                                    let _ = o1.update(cx, |v, cx| {
                                        let cat = v.session.catalog.clone();
                                        v.run("保存冲突文件", None, w, cx, move |db| {
                                            LocalWorkspace::new(db, cat).save_conflict_file(&co1, &p1, &text, false)?;
                                            Ok(Response::Executed(Ok(format!("已保存 {}", p1.display()))).outcome())
                                        });
                                    });
                                }),
                        )
                        .child(
                            Button::new("cf-resolve")
                                .small()
                                .primary()
                                .label("保存并标记已解决")
                                .on_click(move |_, w, cx| {
                                    let text = ed_mark.read(cx).value().to_string();
                                    if has_conflict_markers(&text) {
                                        let _ = o2.update(cx, |v, cx| {
                                            v.error = Some("仍包含冲突标记（<<<<<<< / ======= / >>>>>>>），请清理后再标记已解决。".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let p2 = p2.clone();
                                    let co2 = co2.clone();
                                    let _ = o2.update(cx, |v, cx| {
                                        let cat = v.session.catalog.clone();
                                        v.run("保存并暂存冲突文件", None, w, cx, move |db| {
                                            LocalWorkspace::new(db, cat).save_conflict_file(&co2, &p2, &text, true)?;
                                            Ok(Response::Executed(Ok(format!("已解决并暂存 {}", p2.display()))).outcome())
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
            .and_then(|prof| {
                prof.repositories
                    .iter()
                    .find(|r| r.repo.common.path == co.repo.common.path)
                    .map(|r| r.relative_path.display().to_string())
            })
            .unwrap_or_else(|| co.relative_path.display().to_string())
    }

    /// 读取当前检出对应仓库的已启用命令清单（复用运维页装配逻辑）。
    fn load_git_quick_commands(
        &self,
        co: &CheckoutIdentity,
    ) -> Vec<super::ops::repo_ops::RepoCommand> {
        let Some(prof) = &self.session.profile else {
            return vec![];
        };
        let ws_key = prof.workspace.key;
        let checkout_root = prof.workspace.root.path.join(&co.relative_path);
        let repo_rel = self.primary_repo_rel(co);
        let (policy, origins) = match self.workspace_db().ok() {
            Some(db) => (
                db.read_policy_draft_text(ws_key)
                    .ok()
                    .and_then(|raw| LocalRegistry::parse_policy(&raw).ok())
                    .unwrap_or_default(),
                db.load_command_origins(ws_key).unwrap_or_default(),
            ),
            None => (Default::default(), Default::default()),
        };
        let mut cmds =
            super::ops::repo_ops::assemble_repo_commands(&checkout_root, &repo_rel, &policy).0;
        gitspace_workspace::apply_command_origins(&mut cmds, &repo_rel, &origins);
        if let Some(order) = self.ui_state.repo_command_order.get(&repo_rel) {
            gitspace_workspace::apply_repo_command_order(&mut cmds, order);
        }
        cmds.into_iter()
            .filter(|cmd| !cmd.disabled && !cmd.args.is_empty())
            .collect()
    }

    /// 刷新工作区变更页快捷栏所需的命令列表，并在尚未加载需求库时静默读取。
    pub(super) fn refresh_changes_context(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(co) = self.git.as_ref().map(|p| p.snapshot.checkout.clone()) {
            let cmds = self.load_git_quick_commands(&co);
            if let Some(p) = &mut self.git {
                p.quick_cmds = cmds;
            }
        }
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

    /// 将当前工作区的 Git 行级批注持久化写入本地 `git-annotations.json`。
    fn persist_git_annotations(&self, items: &[gitspace_workspace::GitLineAnnotation]) {
        if let (Some(ws_key), Ok(db)) = (self.workspace_key(), self.workspace_db()) {
            let _ = db.save_git_annotations(ws_key, items);
        }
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

    /// 打开新增或编辑代码行批注弹窗，保存后写入本地持久化文件并展开右侧批注栏。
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
        let Some(checkout_rel) = self
            .git
            .as_ref()
            .map(|p| p.query.checkout.relative_path.display().to_string())
        else {
            return;
        };
        let is_edit = existing.is_some();
        let initial_body = existing.as_ref().map_or("", |n| n.body.as_str()).to_owned();
        let body_input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(4)
                .placeholder("输入代码批注内容（支持多行）")
                .default_value(initial_body)
        });
        let snippet_trimmed: String = snippet.trim().chars().take(160).collect();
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
            let ex_save = existing.clone();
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
                                    .child(snippet_trimmed.clone()),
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
                                    let ex = ex_save.clone();
                                    let _ = o_save.update(cx, |v, cx| {
                                        let next_items = if let Some(p) = &mut v.git {
                                            if let Some(old) = ex {
                                                if let Some(slot) = p
                                                    .annotations
                                                    .items
                                                    .iter_mut()
                                                    .find(|n| n.id == old.id)
                                                {
                                                    slot.body = body;
                                                }
                                            } else {
                                                p.annotations
                                                    .items
                                                    .push(gitspace_workspace::GitLineAnnotation {
                                                    id: gitspace_application::review::Uuid::new_v4(
                                                    ),
                                                    checkout_rel: co,
                                                    file_path: fp,
                                                    side_key: sk,
                                                    left,
                                                    line_no,
                                                    snippet: sn,
                                                    body,
                                                    resolved: false,
                                                    created_at: Self::now_annotation_timestamp(),
                                                });
                                            }
                                            p.annotations.open = true;
                                            Some(p.annotations.items.clone())
                                        } else {
                                            None
                                        };
                                        if let Some(items) = next_items {
                                            v.persist_git_annotations(&items);
                                        }
                                        v.receipt = Some("已保存代码批注".into());
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 切换指定代码批注的解决状态并持久化。
    pub(super) fn toggle_annotation_resolved(
        &mut self,
        id: gitspace_application::review::Uuid,
        cx: &mut Context<Self>,
    ) {
        let next_items = if let Some(p) = &mut self.git {
            if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == id) {
                slot.resolved = !slot.resolved;
            }
            Some(p.annotations.items.clone())
        } else {
            None
        };
        if let Some(items) = next_items {
            self.persist_git_annotations(&items);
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
            self.persist_git_annotations(&items);
            cx.notify();
        }
    }

    /// 跳转到指定批注对应的文件与源码行。
    pub(super) fn jump_to_annotation(
        &mut self,
        note: gitspace_workspace::GitLineAnnotation,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switch_to = self.git.as_ref().and_then(|p| {
            let cur_path = p
                .detail
                .row
                .and_then(|i| p.detail.files.get(i))
                .map(|c| c.path.display().to_string());
            if cur_path.as_deref() == Some(note.file_path.as_str()) {
                return None;
            }
            p.detail
                .files
                .iter()
                .position(|c| c.path.display().to_string() == note.file_path)
        });
        if let Some(idx) = switch_to {
            self.git_patch(idx, w, cx);
            return;
        }
        if let Some(p) = &mut self.git
            && let Some(row_idx) = p.detail.patch.row_for_line(note.left, note.line_no)
        {
            p.patch_scroll
                .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
            cx.notify();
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

    /// 确认更新轻量需求状态（受管项目需求直接跳往「交付与结案」流程）。
    pub(super) fn confirm_change_req_state(
        &mut self,
        req_id: String,
        next_state: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else {
            self.receipt = Some("本区尚未加载需求文档库，请先刷新需求".into());
            cx.notify();
            return;
        };
        let Some(page) = b.pages().find(|p| p.document.key.id == req_id).cloned() else {
            self.receipt = Some(format!("未在文档库中找到需求 {req_id}"));
            cx.notify();
            return;
        };
        if page.document.project.is_some() {
            self.jump_to_work(
                WorkJump {
                    req_id: Some(req_id),
                    repo: None,
                    kind: WorkJumpKind::Delivery,
                },
                w,
                cx,
            );
            return;
        }
        let vault = b.vault().clone();
        let title = page.document.title.clone();
        let prev_state = page
            .document
            .state
            .clone()
            .unwrap_or_else(|| "未设定".into());
        let state_label = match next_state {
            "done" => "已完成 (done)",
            "review" => "待验收 (review)",
            "active" => "进行中 (active)",
            "new" => "新建 (new)",
            _ => next_state,
        };
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_go = owner.clone();
            let v_copy = vault.clone();
            let p_copy = page.clone();
            let id_copy = req_id.clone();
            let fields = [
                ("需求编号", req_id.clone()),
                ("需求标题", title.clone()),
                ("状态变更", format!("{prev_state}  →  {state_label}")),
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
                                .whitespace_normal()
                                .child(val.clone()),
                        ),
                );
            }
            dialog
                .width(px(520.))
                .title("确认更新需求状态")
                .description("将通过受控文档写入协议仅更新 frontmatter 中的 state 字段。")
                .child(card)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("chg-req-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("chg-req-confirm")
                                .small()
                                .primary()
                                .label("确认标记")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let vault = v_copy.clone();
                                    let page = p_copy.clone();
                                    let id_done = id_copy.clone();
                                    let _ = o_go.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            v.apply_req_state_update(
                                                vault, page, id_done, next_state, ticket, w, cx,
                                            );
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 在后台线程执行轻量需求状态更新并在原会话上下文内回写提示。
    #[allow(clippy::too_many_arguments)]
    fn apply_req_state_update(
        &mut self,
        vault: gitspace_workspace::LocalVault,
        page: Arc<gitspace_application::documents::Page>,
        id_done: String,
        next_state: &'static str,
        ticket: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn(async move {
            gitspace_application::documents::set_requirement_state(&vault, page, next_state)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(_) => {
                            v.error = None;
                            v.receipt = Some(format!("已将需求 {id_done} 状态更新为 {next_state}"));
                            v.desk = None;
                            v.read_work(false, w, cx);
                        }
                        Err(gitspace_application::documents::SaveError::Conflict(_)) => {
                            v.error = Some(format!("需求 {id_done} 在外部已变更，请刷新后重试"));
                        }
                        Err(gitspace_application::documents::SaveError::Refused(e)) => {
                            v.error = Some(format!("更新需求状态失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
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

    /// 调用全局默认第三方 AI Agent，基于当前仓库暂存/工作区变更在工作区级后台任务中异步生成多行提交说明。
    /// 切换仓库页签或一级视图不会中止请求，完成后会通知并自动回填至原仓库提交框。
    pub(super) fn generate_commit_message(&mut self, w: &mut Window, cx: &mut Context<Self>) {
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
        let expected_ticket = self.ticket;
        let branch = match &p.snapshot.head {
            gitspace_domain::Head::Branch(name) => name.clone(),
            gitspace_domain::Head::Detached(oid) => {
                let short: String = oid.chars().take(8).collect();
                format!("HEAD@{short}")
            }
        };
        self.commit_hub.jobs.insert(
            job_key.clone(),
            AiCommitJobState::Running {
                repo_label: repo_label.clone(),
            },
        );
        self.receipt = Some(format!("已在后台启动 AI 生成提交说明 · {repo_label}"));
        cx.notify();

        let task = cx.background_spawn(async move {
            gitspace_workspace::facade::generate_ai_commit_message(&db, &repo_root, &branch)
        });

        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != expected_ticket {
                        return;
                    }
                    v.commit_hub.jobs.remove(&job_key);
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
}

/// 批量解决文本冲突标记的模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictBatchMode {
    Ours,
    Theirs,
    Both,
}

/// 判断文本中是否仍包含任意 Git 冲突标记行。
fn has_conflict_markers(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("<<<<<<<") || l.starts_with("=======") || l.starts_with(">>>>>>>"))
}

/// 统计完整成对的 Git 冲突块数量（兼容标准二路与 diff3 三路标记）。
fn count_conflict_blocks(text: &str) -> usize {
    let mut state = 0u8;
    let mut count = 0usize;
    for line in text.lines() {
        if line.starts_with("<<<<<<<") {
            state = 1;
        } else if state == 1 && line.starts_with("=======") {
            state = 2;
        } else if state == 2 && line.starts_with(">>>>>>>") {
            count += 1;
            state = 0;
        }
    }
    count
}

/// 批量按指定策略消解全部完整冲突块；未闭合的异常块原样保留以防误删。
fn resolve_conflict_markers(text: &str, mode: ConflictBatchMode) -> String {
    let mut out = String::with_capacity(text.len());
    let mut raw_block = Vec::<&str>::new();
    let mut ours = Vec::<&str>::new();
    let mut theirs = Vec::<&str>::new();
    // 0: normal, 1: ours, 2: base (diff3), 3: theirs
    let mut state = 0u8;
    for seg in text.split_inclusive('\n') {
        let bare = seg.trim_end_matches(['\r', '\n']);
        match state {
            0 => {
                if bare.starts_with("<<<<<<<") {
                    raw_block.clear();
                    ours.clear();
                    theirs.clear();
                    raw_block.push(seg);
                    state = 1;
                } else {
                    out.push_str(seg);
                }
            }
            1 => {
                raw_block.push(seg);
                if bare.starts_with("|||||||") {
                    state = 2;
                } else if bare.starts_with("=======") {
                    state = 3;
                } else {
                    ours.push(seg);
                }
            }
            2 => {
                raw_block.push(seg);
                if bare.starts_with("=======") {
                    state = 3;
                }
            }
            _ => {
                raw_block.push(seg);
                if bare.starts_with(">>>>>>>") {
                    match mode {
                        ConflictBatchMode::Ours => {
                            for s in &ours {
                                out.push_str(s);
                            }
                        }
                        ConflictBatchMode::Theirs => {
                            for s in &theirs {
                                out.push_str(s);
                            }
                        }
                        ConflictBatchMode::Both => {
                            for s in &ours {
                                out.push_str(s);
                            }
                            for s in &theirs {
                                out.push_str(s);
                            }
                        }
                    }
                    raw_block.clear();
                    ours.clear();
                    theirs.clear();
                    state = 0;
                } else {
                    theirs.push(seg);
                }
            }
        }
    }
    if state != 0 {
        for s in raw_block {
            out.push_str(s);
        }
    }
    out
}

/// 返回 `after_line_1based` 之后下一个冲突起点（1-based）；若到达末尾则环绕回第一处。
fn next_conflict_line(text: &str, after_line_1based: usize) -> Option<usize> {
    let mut first = None;
    for (idx, line) in text.lines().enumerate() {
        if line.starts_with("<<<<<<<") {
            let line_no = idx + 1;
            if first.is_none() {
                first = Some(line_no);
            }
            if line_no > after_line_1based {
                return Some(line_no);
            }
        }
    }
    first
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

#[cfg(test)]
mod tests {
    use super::*;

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
                repo_label: "repo-a".to_owned(),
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
                repo_label: "repo-c".to_owned(),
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
        let oid = Oid::parse("3333333333333333333333333333333333333333")
            .unwrap_or_else(Oid::uncommitted);
        let q_all = Query::new(co.clone());
        assert!(refs::ref_included_in_query("refs/heads/main", &q_all));
        assert!(!refs::ref_included_in_query("stash@{0}", &q_all));

        let mut q_black = Query::new(co.clone());
        q_black.excluded_ref_names.insert("refs/heads/tmp/".to_owned());
        q_black.excluded_ref_names.insert("refs/heads/old".to_owned());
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
}
