//! 需求首页。编辑、预览、确认和恢复都在当前工作区内完成，切区不携带输入实体。

mod changes;
mod delivery;
mod rounds;
mod trees;
mod view;
use super::*;
use gitspace_application::{
    documents::{DocumentStore, Page, SaveError},
    work::{
        Action, Focus, Notebook, Proposal, TaskInput, WorkPlan, WorkStore, confirm_work,
        prepare_work, project_policy,
    },
};
use gitspace_domain::{
    CheckoutIdentity,
    documents::{Kind, Workflow},
};
use gitspace_workspace::{LocalVault, Shelf, VaultPlan, VaultStatus};
use gpui_kit::component::{
    input::{InputEvent, InputState, TextareaState},
    resizable::{ResizableState, h_resizable, resizable_panel},
};
use std::{collections::BTreeMap, sync::Arc};

/// 活跃工作树与需求关联项（指向真实 Git 检出身份，不依赖先建档）。
#[derive(Clone, Debug)]
pub(super) struct WorktreeLink {
    /// 主检出相对路径（如 `backend`）。
    pub(super) repo: String,
    /// 当前分支名或游离提交标签。
    pub(super) branch: String,
    /// 工作树磁盘绝对路径。
    pub(super) path: PathBuf,
    /// 解析后的真实工作树检出身份。
    pub(super) checkout: CheckoutIdentity,
}

/// 从本地活跃工作树聚合出的需求条目（可已建档或尚未建档）。
#[derive(Clone, Debug)]
pub(super) struct DiscoveredReq {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) worktrees: Vec<WorktreeLink>,
}

/// 从工作树分支名或目录路径中提取通用需求编号与可读标题（零客户硬编码）。
pub(super) fn extract_req_from_worktree(branch: &str, path: &Path) -> Option<(String, String)> {
    let is_req_id = |s: &str| {
        s.len() >= 5
            && s.len() <= 64
            && s.is_ascii()
            && s.bytes().any(|b| b.is_ascii_digit())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && s.contains('-')
    };
    fn clean_branch(b: &str) -> &str {
        let mut s = b.trim();
        for pfx in ["feature/", "feat/", "task/", "fix/", "hotfix/", "praxis/"] {
            if let Some(rest) = s.strip_prefix(pfx) {
                s = rest;
                break;
            }
        }
        s
    }
    let parse_segment = |seg: &str| -> Option<(String, String)> {
        let mut parts = seg.split("__").filter(|p| !p.is_empty());
        let first = parts.next()?;
        let second = parts.next()?;
        if is_req_id(first) {
            Some((first.to_owned(), second.to_owned()))
        } else if is_req_id(second) {
            Some((second.to_owned(), first.to_owned()))
        } else {
            None
        }
    };

    let br = clean_branch(branch);
    if !br.is_empty()
        && let Some(hit) = parse_segment(br)
    {
        return Some(hit);
    }
    for comp in path.components().rev().take(2) {
        if let Some(name) = comp.as_os_str().to_str()
            && let Some(hit) = parse_segment(name)
        {
            return Some(hit);
        }
    }
    None
}

/// 扫描当前工作区全部已登记仓库的活跃关联工作树，按需求编号聚合（只读、零副作用）。
pub(super) fn scan_worktree_reqs(
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
) -> BTreeMap<String, DiscoveredReq> {
    scan_worktree_reqs_and_templates(db, catalog, profile).0
}

/// 单次遍历同时聚合需求关联工作树与本地模板开发环境工作树（`.templates`）。
pub(super) fn scan_worktree_reqs_and_templates(
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
) -> (BTreeMap<String, DiscoveredReq>, Vec<WorktreeLink>) {
    let port = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut map: BTreeMap<String, DiscoveredReq> = BTreeMap::new();
    let mut templates: Vec<WorktreeLink> = Vec::new();
    for primary in &profile.repositories {
        let repo_rel = primary.relative_path.display().to_string();
        let Ok(options) = port.repo_checkout_options(primary) else {
            continue;
        };
        for opt in options {
            if opt.is_primary {
                continue;
            }
            if crate::preview::git::commands::is_template_worktree_path(&opt.path) {
                if !templates.iter().any(|w| w.path == opt.path)
                    && let Ok(checkout) = port.resolve_worktree(primary, &opt.path)
                {
                    templates.push(WorktreeLink {
                        repo: repo_rel.clone(),
                        branch: opt.branch,
                        path: opt.path,
                        checkout,
                    });
                }
                continue;
            }
            let Some((id, title)) = extract_req_from_worktree(&opt.branch, &opt.path) else {
                continue;
            };
            let Ok(checkout) = port.resolve_worktree(primary, &opt.path) else {
                continue;
            };
            let entry = map.entry(id.clone()).or_insert_with(|| DiscoveredReq {
                id,
                title: title.clone(),
                worktrees: Vec::new(),
            });
            if !entry.worktrees.iter().any(|w| w.path == opt.path) {
                entry.worktrees.push(WorktreeLink {
                    repo: repo_rel.clone(),
                    branch: opt.branch,
                    path: opt.path,
                    checkout,
                });
            }
        }
    }
    templates.sort_by(|a, b| a.repo.cmp(&b.repo).then_with(|| a.path.cmp(&b.path)));
    (map, templates)
}

/// 后台快照，不含其他区的任务、搜索词或凭据。
pub(super) struct Snapshot {
    vault: LocalVault,
    shelf: Arc<Shelf>,
    approved: BTreeSet<String>,
    book: Notebook,
    worktree_reqs: BTreeMap<String, DiscoveredReq>,
    template_worktrees: Vec<WorktreeLink>,
    worktrees_scanned: bool,
}

/// 首页只读取已绑定的主记录。通过独立凭据核实已声明状态，无需访问 Git。
pub(super) fn load(vault: LocalVault, new: bool) -> io::Result<Outcome> {
    Ok(Response::Loaded(snapshot(vault)?, new).outcome())
}

/// 读取需求主记录并同步聚合各仓库活跃关联工作树与本地模板环境。
fn load_with_worktrees(
    vault: LocalVault,
    new: bool,
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
) -> io::Result<Outcome> {
    let mut data = snapshot(vault)?;
    let (reqs, templates) = scan_worktree_reqs_and_templates(db, catalog, profile);
    data.worktree_reqs = reqs;
    data.template_worktrees = templates;
    data.worktrees_scanned = true;
    Ok(Response::Loaded(data, new).outcome())
}

/// 流转后同一窗口重新核准主记录与立项凭据，再恢复需求选择。
fn snapshot(vault: LocalVault) -> io::Result<Snapshot> {
    let book = vault.notebook()?;
    let shelf = Arc::new(vault.refresh(None, false)?);
    let mut approved = BTreeSet::new();
    for (id, page) in &shelf.library.pages {
        if page.document.project.is_some() && vault.approved(page)? {
            approved.insert(id.clone());
        }
    }
    Ok(Snapshot {
        vault,
        shelf,
        approved,
        book,
        worktree_reqs: BTreeMap::new(),
        template_worktrees: Vec::new(),
        worktrees_scanned: false,
    })
}

/// 应用结果须先通过窗口序号核对。已写入后的刷新失败不能当作可重复提交的失败。
pub(super) enum Response {
    Verify(Box<gitspace_application::jobs::Plan>),
    NoVault,
    Ask(VaultPlan, PathBuf),
    Loaded(Snapshot, bool),
    Changed(Notebook, bool),
    Review(Review),
    Changes(Box<changes::Loaded>),
    DeliveryPlan(Box<gitspace_application::delivery::Plan>),
    Reopen(Box<gitspace_application::rounds::Reopen>),
    Prior(Arc<Page>),
    Delivered(Snapshot, Option<Box<delivery::Panel>>, String),
    Published(String, Option<String>),
}

impl Response {
    /// 统一走窗口已存在的串行调度。
    fn outcome(self) -> Outcome {
        Outcome::Work(Box::new(self))
    }
}

/// 只读配置核对与可消费的业务确认计划严格分开。
pub(super) enum Review {
    Inspect(Box<PolicyPlan>),
    Decide(Box<WorkPlan>),
    Trees(Box<trees::Panel>),
    Delivery(Box<delivery::Panel>),
}

/// 同一仓被取消再勾选时恢复分工输入；身份失效的旧仓保留提示供显式移出。
struct Row {
    name: String,
    checked: bool,
    chosen: TaskInput,
    current: Option<TaskInput>,
    item: Entity<InputState>,
    overrides: Entity<InputState>,
}

/// 只承载可编辑内容。立项不开放工作流状态或手工审批字段。
struct Form {
    draft: Proposal,
    id: Entity<InputState>,
    title: Entity<InputState>,
    slug: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<TextareaState>,
    evidence: Entity<InputState>,
    remaining: Entity<InputState>,
    rows: Vec<Row>,
}

impl Form {
    /// 当前登记与旧草稿取并集，原仓消失必须由用户明确处理。
    fn new(
        draft: Proposal,
        profile: &gitspace_application::Registration,
        window: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> io::Result<Self> {
        let mut known = BTreeMap::new();
        for checkout in &profile.repositories {
            let name = checkout
                .relative_path
                .to_str()
                .ok_or_else(|| io::Error::other("仓路径不可表示"))?;
            known.insert(name.to_owned(), TaskInput::for_checkout(checkout)?);
        }
        let mut input = |value: &str, hint: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value.to_owned())
            })
        };
        let id = input(&draft.id, "业务编号或默认 ID");
        let title = input(&draft.title, "需求标题");
        let slug = input(
            &draft.slug,
            "可选简短概述（如：工作树中文简述；留空按标题推导）",
        );
        let tags_joined = draft.tags.join(", ");
        let tags = input(&tags_joined, "业务标签（逗号分隔，如：报工, 质检, PDA）");
        let evidence = input(&draft.evidence, "材料、文件位置或复现依据");
        let remaining = input(&draft.remaining, "明确未验证项，若已核实全部请填写「无」");
        let mut rows = vec![];
        if draft.action != Action::Conclude {
            let names = known
                .keys()
                .chain(draft.tasks.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            for name in names {
                let current = known.remove(&name);
                let saved = draft.tasks.get(&name);
                let chosen = saved
                    .or(current.as_ref())
                    .ok_or_else(|| io::Error::other("仓信息缺失"))?
                    .clone();
                rows.push(Row {
                    name,
                    current,
                    checked: saved.is_some(),
                    item: input(&chosen.item, "本仓的子项、预期结果或调查范围"),
                    overrides: input(&chosen.overrides, "可选需求差量 JSON · 留空继承"),
                    chosen,
                });
            }
        }
        let text = if draft.action == Action::Conclude {
            &draft.conclusion
        } else {
            &draft.body
        };
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .default_value(text.clone())
        });
        Ok(Self {
            draft,
            id,
            title,
            slug,
            tags,
            body,
            evidence,
            remaining,
            rows,
        })
    }

    /// 点击时捕获全部输入，隐藏行不会误入计划。
    fn capture(&self, cx: &App) -> Proposal {
        let mut draft = self.draft.clone();
        if draft.action == Action::Conclude {
            draft.conclusion = self.body.read(cx).value().to_string();
            draft.evidence = self.evidence.read(cx).value().to_string();
            draft.remaining = self.remaining.read(cx).value().to_string();
        } else {
            if draft.action == Action::Create {
                draft.title = self.title.read(cx).value().to_string();
                draft.slug = self.slug.read(cx).value().trim().to_owned();
                draft.tags = gitspace_domain::documents::normalize_tags(
                    self.tags
                        .read(cx)
                        .value()
                        .split([',', '，', ';', '；'])
                        .map(str::to_owned),
                );
                draft.id = self.id.read(cx).value().trim().to_owned();
                draft.body = self.body.read(cx).value().to_string();
            }
            draft.tasks.clear();
            for row in self.rows.iter().filter(|r| r.checked) {
                let mut task = row.chosen.clone();
                task.item = row.item.read(cx).value().to_string();
                task.overrides = row.overrides.read(cx).value().to_string();
                draft.tasks.insert(row.name.clone(), task);
            }
        }
        draft
    }
}

/// 列表项焦点：既支持已保存的文档/草稿，也支持由活跃工作树自动聚合出的未建档需求。
#[derive(Clone, Debug, PartialEq, Eq)]
enum ItemFocus {
    Saved(Focus),
    Worktree(String),
}

/// 列表展示真实文档、多份未发布的草稿以及仅存在于活跃工作树的需求。
struct Entry {
    focus: ItemFocus,
    title: String,
    id: String,
    state: &'static str,
    rel_path: Option<PathBuf>,
    tags: Vec<String>,
}

/// 需求左侧目录树投影行（供 `uniform_list` 虚拟滚动渲染）。
#[derive(Clone, Debug)]
enum WorkTreeRow {
    Dir {
        key: String,
        name: String,
        depth: usize,
        count: usize,
        folded: bool,
    },
    Item {
        entry_idx: usize,
        depth: usize,
    },
}

/// 构建需求目录树的临时树节点。
#[derive(Default)]
struct WorkNode {
    dirs: BTreeMap<String, WorkNode>,
    items: Vec<usize>,
}

impl WorkNode {
    fn count(&self) -> usize {
        self.items.len() + self.dirs.values().map(WorkNode::count).sum::<usize>()
    }

    fn is_hoistable_req(&self, name: &str) -> bool {
        self.dirs.is_empty() && self.items.len() == 1 && name.contains("__")
    }

    fn flatten(
        &self,
        prefix: &str,
        depth: usize,
        entries: &[Entry],
        folded: &BTreeSet<String>,
        searching: bool,
        out: &mut Vec<WorkTreeRow>,
    ) {
        let mut hoisted: Vec<usize> = Vec::new();
        let mut dir_names: Vec<&String> = self.dirs.keys().collect();
        // 4 位年份与 2 位月份目录倒序（如 2026 在 2025 前、12 在 11 前），其余目录按字典序升序。
        let is_year = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit());
        let is_month = |s: &str| {
            s.len() == 2
                && s.bytes().all(|b| b.is_ascii_digit())
                && matches!(s.parse::<u8>(), Ok(1..=12))
        };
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
            if child.is_hoistable_req(name) {
                hoisted.extend(child.items.iter().copied());
                continue;
            }
            // 单链空目录紧凑合并（Compact Folders），但不吞并可提升的原生需求目录。
            let mut compact_name = name.clone();
            let mut node = child;
            while node.items.is_empty() && node.dirs.len() == 1 {
                let Some((sub_name, sub_node)) = node.dirs.iter().next() else {
                    break;
                };
                if sub_node.is_hoistable_req(sub_name) {
                    break;
                }
                compact_name.push('/');
                compact_name.push_str(sub_name);
                node = sub_node;
            }
            let key = format!("{prefix}/{compact_name}");
            let is_folded = !searching && folded.contains(&key);
            out.push(WorkTreeRow::Dir {
                key: key.clone(),
                name: compact_name,
                depth,
                count: node.count(),
                folded: is_folded,
            });
            if !is_folded {
                node.flatten(&key, depth + 1, entries, folded, searching, out);
            }
        }
        let mut items: Vec<usize> = self.items.iter().chain(hoisted.iter()).copied().collect();
        items.sort_by(|a, b| entries[*b].id.cmp(&entries[*a].id));
        for entry_idx in items {
            out.push(WorkTreeRow::Item { entry_idx, depth });
        }
    }
}

/// 将可见需求项按目录树或平铺模式投影为虚拟列表行。
fn build_work_tree(
    entries: &[Entry],
    req_root_dir: &str,
    tree_mode: bool,
    folded: &BTreeSet<String>,
    searching: bool,
) -> Vec<WorkTreeRow> {
    if !tree_mode {
        return (0..entries.len())
            .map(|entry_idx| WorkTreeRow::Item {
                entry_idx,
                depth: 0,
            })
            .collect();
    }
    let mut draft_indices = Vec::new();
    let mut worktree_indices = Vec::new();
    let mut root_node = WorkNode::default();
    let req_root_clean = req_root_dir.trim_matches('/');
    for (idx, entry) in entries.iter().enumerate() {
        match &entry.focus {
            ItemFocus::Saved(Focus::Draft(_)) => draft_indices.push(idx),
            ItemFocus::Worktree(_) => worktree_indices.push(idx),
            ItemFocus::Saved(Focus::Page(_, _)) => {
                let mut cursor = &mut root_node;
                if let Some(rel) = &entry.rel_path
                    && let Some(parent) = rel.parent()
                {
                    let mut parts = parent
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty() && s != ".")
                        .peekable();
                    if !req_root_clean.is_empty()
                        && parts.peek().is_some_and(|p| p == req_root_clean)
                    {
                        let _ = parts.next();
                    }
                    for seg in parts {
                        cursor = cursor.dirs.entry(seg).or_default();
                    }
                }
                cursor.items.push(idx);
            }
        }
    }
    let mut out = Vec::new();
    if !draft_indices.is_empty() {
        let key = "@group:drafts".to_owned();
        let is_folded = !searching && folded.contains(&key);
        out.push(WorkTreeRow::Dir {
            key: key.clone(),
            name: "草稿".into(),
            depth: 0,
            count: draft_indices.len(),
            folded: is_folded,
        });
        if !is_folded {
            for entry_idx in draft_indices {
                out.push(WorkTreeRow::Item {
                    entry_idx,
                    depth: 1,
                });
            }
        }
    }
    if !worktree_indices.is_empty() {
        let key = "@group:worktrees".to_owned();
        let is_folded = !searching && folded.contains(&key);
        out.push(WorkTreeRow::Dir {
            key: key.clone(),
            name: "活跃工作树（待建档）".into(),
            depth: 0,
            count: worktree_indices.len(),
            folded: is_folded,
        });
        if !is_folded {
            worktree_indices.sort_by(|a, b| entries[*b].id.cmp(&entries[*a].id));
            for entry_idx in worktree_indices {
                out.push(WorkTreeRow::Item {
                    entry_idx,
                    depth: 1,
                });
            }
        }
    }
    root_node.flatten("@req", 0, entries, folded, searching, &mut out);
    out
}

/// 当前需求列表的过滤方式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Pending,
    Drafts,
    Closed,
}

/// 内嵌工作台。状态仅对所属工作区和本次快照有效。
pub(super) struct Board {
    data: Snapshot,
    search: Entity<InputState>,
    _changes: Subscription,
    scroll: UniformListScrollHandle,
    panes: Entity<ResizableState>,
    _sizing: Subscription,
    filter: Filter,
    tag_filters: BTreeSet<String>,
    tag_match_all: bool,
    available_tags: Vec<(String, usize)>,
    entries: Vec<Entry>,
    tree_mode: bool,
    folded_dirs: BTreeSet<String>,
    tree_rows: Vec<WorkTreeRow>,
    current: Option<Focus>,
    selected_worktree: Option<String>,
    form: Option<Form>,
    pub(super) review: Option<Review>,
    pub(super) changes: Option<changes::Panel>,
    repo: usize,
}

impl Board {
    /// 只读访问当前需求库中已加载的文档页，供 Git 视图关联受管工作树。
    pub(super) fn pages(&self) -> impl Iterator<Item = &Arc<Page>> {
        self.data.shelf.library.pages.values()
    }

    /// 只读访问当前需求库文档存储句柄，供变更页受控更新轻量需求状态。
    pub(super) fn vault(&self) -> &LocalVault {
        &self.data.vault
    }

    /// 只读访问当前快照的文档库（用于链接解析与会话目录文档查询）。
    pub(super) fn library(&self) -> &gitspace_application::documents::Library {
        &self.data.shelf.library
    }

    /// 只读访问本工作区检测到的全部本地开发模板工作树（`.templates`）。
    pub(super) fn template_worktrees(&self) -> &[WorktreeLink] {
        &self.data.template_worktrees
    }

    /// 只读访问当前需求库中已出现的业务标签及频次统计（频次降序）。
    pub(super) fn available_tags(&self) -> &[(String, usize)] {
        &self.available_tags
    }

    /// 返回 `(需求总数, 进行中/验收中数, 草稿数)` 供顶栏/底栏摘要使用。
    pub(super) fn summary_counts(&self) -> (usize, usize, usize) {
        let mut active = 0usize;
        let mut reqs = 0usize;
        for p in self.data.shelf.library.pages.values() {
            if p.document.kind != Kind::Requirement {
                continue;
            }
            reqs += 1;
            if matches!(p.document.state.as_deref(), Some("active" | "review")) {
                active += 1;
            }
        }
        let drafts = self.data.book.drafts.len();
        (reqs + drafts, active, drafts)
    }

    /// 返回当前生效的多选标签筛选个数。
    pub(super) fn tag_filter_count(&self) -> usize {
        self.tag_filters.len()
    }

    /// 清空全部标签筛选条件并刷新列表。
    pub(super) fn clear_tag_filters(&mut self, cx: &App) {
        self.tag_filters.clear();
        self.update(cx);
    }

    /// 返回当前选中需求项的 `(编号, 状态标签)` 轻量摘要。
    pub(super) fn selected_summary(&self) -> Option<(String, &'static str)> {
        let cur = self.active_focus()?;
        let entry = self.entries.iter().find(|e| e.focus == cur)?;
        Some((entry.id.clone(), entry.state))
    }

    /// 返回当前文档库根路径。
    pub(super) fn vault_root_path(&self) -> &Path {
        self.data.vault.root()
    }

    /// 当前列表高亮焦点（统一映射文档/草稿与工作树聚合需求）。
    fn active_focus(&self) -> Option<ItemFocus> {
        if let Some(id) = &self.selected_worktree {
            Some(ItemFocus::Worktree(id.clone()))
        } else {
            self.current.clone().map(ItemFocus::Saved)
        }
    }

    /// 当前选中的仅工作树需求（未建档）。
    fn worktree_req(&self) -> Option<&DiscoveredReq> {
        let id = self.selected_worktree.as_deref()?;
        self.data.worktree_reqs.get(id)
    }

    /// 定位并选中指定需求 ID（优先已建档文档，其次活跃工作树聚合需求）。
    pub(super) fn select_id(&mut self, id: &str, cx: &App) -> bool {
        if let Some(page) = self.data.shelf.library.pages.get(id) {
            let round = page.document.round.unwrap_or(1);
            self.filter = Filter::All;
            self.selected_worktree = None;
            self.current = Some(Focus::Page(id.to_owned(), round));
            self.form = None;
            self.review = None;
            self.changes = None;
            self.update(cx);
            self.unfold_selected();
            self.rebuild_tree(cx);
            true
        } else if self.data.worktree_reqs.contains_key(id) {
            self.filter = Filter::All;
            self.current = None;
            self.selected_worktree = Some(id.to_owned());
            self.form = None;
            self.review = None;
            self.changes = None;
            self.update(cx);
            self.unfold_selected();
            self.rebuild_tree(cx);
            true
        } else {
            false
        }
    }

    /// 只读策略核对不持有未保存的表单。
    pub(super) fn has_form(&self) -> bool {
        self.form.is_some()
    }

    /// 搜索与状态过滤共用同一可见集合，自动合并仅存于活跃工作树的需求。
    fn update(&mut self, cx: &App) {
        let key = self.search.read(cx).value().to_lowercase();
        let mut rows = vec![];
        for draft in self.data.book.drafts.values() {
            rows.push(Entry {
                focus: ItemFocus::Saved(Focus::Draft(draft.token)),
                title: if draft.title.trim().is_empty() {
                    "未命名草稿".into()
                } else {
                    draft.title.clone()
                },
                id: draft.id.clone(),
                state: "草稿",
                rel_path: None,
                tags: draft.tags.clone(),
            });
        }
        let mut seen_ids = BTreeSet::new();
        let mut req_rows = vec![];
        for (id, p) in &self.data.shelf.library.pages {
            let d = &p.document;
            if d.kind != Kind::Requirement {
                continue;
            }
            seen_ids.insert(id.clone());
            let has_wt = self.data.worktree_reqs.contains_key(id);
            let state = if d.project.is_none() {
                match d.state.as_deref() {
                    Some("done") => "完成",
                    Some("review") => "验收中",
                    Some("active") => "进行中",
                    Some("new") => "新建",
                    _ if has_wt => "进行中",
                    _ => "待立项",
                }
            } else if !self.data.approved.contains(id) {
                "待核实"
            } else {
                match d.state.as_deref() {
                    Some("new") if has_wt => "进行中",
                    Some("new") => "新建",
                    Some("active") => "进行中",
                    Some("done") => "完成",
                    Some("review") => "验收中",
                    _ => "待核实",
                }
            };
            req_rows.push(Entry {
                focus: ItemFocus::Saved(Focus::Page(id.clone(), d.round.unwrap_or_default())),
                title: d.title.clone(),
                id: id.clone(),
                state,
                rel_path: Some(p.path.clone()),
                tags: d.tags.clone(),
            });
        }
        // 将尚无文档的活跃工作树需求直接并入需求列表，避免 Git 跳需求报「未登记」。
        for (id, req) in &self.data.worktree_reqs {
            if seen_ids.contains(id) {
                continue;
            }
            req_rows.push(Entry {
                focus: ItemFocus::Worktree(id.clone()),
                title: req.title.clone(),
                id: id.clone(),
                state: "进行中",
                rel_path: None,
                tags: Vec::new(),
            });
        }
        // 最新编号排在最前，方便直接继续当前需求。
        req_rows.sort_by(|a, b| b.id.cmp(&a.id));
        rows.extend(req_rows);
        // 统计全部需求与草稿的业务标签频次（大小写不敏感合并，保留首次展示写法）。
        let mut tag_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for e in &rows {
            for tag in &e.tags {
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
        let valid_keys: BTreeSet<String> = self
            .available_tags
            .iter()
            .map(|(t, _)| t.to_lowercase())
            .collect();
        self.tag_filters.retain(|k| valid_keys.contains(k));
        rows.retain(|e| {
            (key.is_empty()
                || e.title.to_lowercase().contains(&key)
                || e.id.to_lowercase().contains(&key)
                || e.tags.iter().any(|t| t.to_lowercase().contains(&key)))
                && (self.tag_filters.is_empty()
                    || if self.tag_match_all {
                        self.tag_filters
                            .iter()
                            .all(|want| e.tags.iter().any(|t| t.to_lowercase() == *want))
                    } else {
                        e.tags
                            .iter()
                            .any(|t| self.tag_filters.contains(&t.to_lowercase()))
                    })
                && match self.filter {
                    Filter::All => true,
                    Filter::Pending => !matches!(e.state, "完成" | "草稿"),
                    Filter::Drafts => e.state == "草稿",
                    Filter::Closed => e.state == "完成",
                }
        });
        let cur = self.active_focus();
        if !rows.iter().any(|r| Some(&r.focus) == cur.as_ref()) {
            match rows.first().map(|r| &r.focus) {
                Some(ItemFocus::Saved(f)) => {
                    self.current = Some(f.clone());
                    self.selected_worktree = None;
                }
                Some(ItemFocus::Worktree(id)) => {
                    self.current = None;
                    self.selected_worktree = Some(id.clone());
                }
                None => {
                    self.current = None;
                    self.selected_worktree = None;
                }
            }
        }
        self.entries = rows;
        self.rebuild_tree(cx);
    }

    /// 依据当前过滤结果、目录树开关与折叠状态重建可视行。
    fn rebuild_tree(&mut self, cx: &App) {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.tree_rows = build_work_tree(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            self.tree_mode,
            &self.folded_dirs,
            searching,
        );
        self.locate();
    }

    /// 展开当前选中项所属的所有祖先目录，确保跳转定位后条目立即可见。
    fn unfold_selected(&mut self) {
        let Some(cur) = self.active_focus() else {
            return;
        };
        let Some(entry_idx) = self.entries.iter().position(|e| e.focus == cur) else {
            return;
        };
        let full = build_work_tree(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            true,
            &BTreeSet::new(),
            false,
        );
        let mut stack: Vec<(usize, String)> = Vec::new();
        for row in full {
            match row {
                WorkTreeRow::Dir { key, depth, .. } => {
                    while stack.last().is_some_and(|(d, _)| *d >= depth) {
                        stack.pop();
                    }
                    stack.push((depth, key));
                }
                WorkTreeRow::Item {
                    entry_idx: idx,
                    depth,
                } => {
                    if idx == entry_idx {
                        for (d, k) in &stack {
                            if *d < depth {
                                self.folded_dirs.remove(k);
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    /// 收集当前可见需求集合下的全部目录键（供一键折叠全部）。
    fn all_dir_keys(&self) -> BTreeSet<String> {
        build_work_tree(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            true,
            &BTreeSet::new(),
            false,
        )
        .into_iter()
        .filter_map(|row| match row {
            WorkTreeRow::Dir { key, .. } => Some(key),
            WorkTreeRow::Item { .. } => None,
        })
        .collect()
    }

    /// 保留同一对象在目录树或平铺列表中的滚动位置。
    fn locate(&self) {
        let cur = self.active_focus();
        if let Some(pos) = self.tree_rows.iter().position(|row| match row {
            WorkTreeRow::Item { entry_idx, .. } => self
                .entries
                .get(*entry_idx)
                .is_some_and(|r| Some(&r.focus) == cur.as_ref()),
            WorkTreeRow::Dir { .. } => false,
        }) {
            self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
        }
    }

    /// 原文只从本次单区集合取得。
    pub(super) fn page(&self) -> Option<&Arc<Page>> {
        let Focus::Page(id, round) = self.current.as_ref()? else {
            return None;
        };
        self.data
            .shelf
            .library
            .pages
            .get(id)
            .filter(|p| p.document.round == Some(*round))
    }

    /// 当前选择的草稿。
    fn draft(&self) -> Option<&Proposal> {
        let Focus::Draft(token) = self.current.as_ref()? else {
            return None;
        };
        self.data.book.drafts.get(token)
    }

    /// 首页搜索不抢占正在输入的正文。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if self.form.is_none() && self.review.is_none() && self.changes.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx)
        }
    }

    /// 底部明确区分草稿、计划和已确认的需求。
    pub(super) fn status(&self) -> String {
        if let Some(p) = &self.changes {
            return p.status();
        }
        if let Some(Review::Trees(page)) = &self.review {
            return page.status();
        }
        if let Some(Review::Delivery(page)) = &self.review {
            return page.status();
        }
        if let Some(Review::Decide(plan)) = &self.review {
            return if plan.allowed() {
                "待确认 · 仅更新本区主记录及收据，不执行 Git 或安装".into()
            } else {
                "配置冲突 · 请核对选中仓的差量和来源".into()
            };
        }
        if self.form.is_some() {
            return "正在编辑 · 暂存后可切换需求，正常关窗时保存草稿".into();
        }
        if let Some(message) = &self.data.shelf.warning {
            return format!("{message} · 请在文档页核对");
        }
        format!(
            "{} 条可见  ·  {} 份草稿  ·  {}",
            self.entries.len(),
            self.data.book.drafts.len(),
            self.data.vault.root().display()
        )
    }
}

impl WorkspacePreview {
    /// 草稿保护覆盖系统关窗、选择目录和切换客户。
    pub(super) fn editing_work(&self) -> bool {
        self.board
            .as_ref()
            .is_some_and(|b| b.form.is_some() || b.review.is_some() || b.changes.is_some())
    }

    /// 从其他视图（如 Git 受管工作树）直达需求详情、审阅或分轨交付。
    pub(super) fn jump_to_work(
        &mut self,
        jump: WorkJump,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = None;
        self.policy = None;
        self.error = None;
        self.set_active_view(PrimaryView::Work, cx);
        if self.board.is_some() {
            self.apply_work_jump(jump, window, cx);
        } else {
            self.pending_work_jump = Some(jump);
            self.read_work(false, window, cx);
        }
        cx.notify();
    }

    /// 在需求文档库已加载的前提下执行跨视图定位与子页跳转。
    fn apply_work_jump(&mut self, jump: WorkJump, window: &mut Window, cx: &mut Context<Self>) {
        let Some(req_id) = jump.req_id else {
            self.focus_if_active(window, cx);
            return;
        };
        let found_repo = self.board.as_mut().and_then(|b| {
            if !b.select_id(&req_id, cx) {
                return None;
            }
            let repo = jump.repo.clone().or_else(|| {
                b.page()
                    .and_then(|p| p.document.project.as_ref())
                    .and_then(|proj| proj.repositories.first())
                    .map(|r| r.repo.clone())
            });
            Some(repo)
        });
        let Some(repo_opt) = found_repo else {
            self.receipt = Some(format!("本区文档库未登记需求 {req_id}，已切至需求页"));
            self.focus_if_active(window, cx);
            return;
        };
        match (jump.kind, repo_opt) {
            (WorkJumpKind::Changes, Some(repo)) => {
                self.open_changes(repo, None, None, window, cx);
            }
            (WorkJumpKind::Delivery, Some(repo)) => {
                self.open_delivery(repo, window, cx);
            }
            _ => {
                self.focus_if_active(window, cx);
            }
        }
    }

    /// 已有绑定恢复真实需求，无绑定只在点击新建时复用文档根确认窗口。
    pub(super) fn read_work(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        if self.editing_work() {
            return;
        }
        let entry = profile.workspace.clone();
        let catalog = self.session.catalog.clone();
        let prof = profile.clone();
        self.run_read(
            Lane::Work,
            "读取需求",
            Some(format!("{}:{new}", entry.key.0)),
            window,
            cx,
            move |db, _| match db.inspect_vault(&entry)? {
                VaultStatus::Ready(vault) => load_with_worktrees(vault, new, &db, &catalog, &prof),
                VaultStatus::Proposed(plan) if new => {
                    Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                }
                VaultStatus::Proposed(_) => Ok(Response::NoVault.outcome()),
            },
        );
    }

    /// 工作区结果统一还原焦点与列表。成功发布后先清掉旧确认计划再重新取主记录。
    pub(super) fn show_work(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Reopen(plan) => self.confirm_round(*plan, window, cx),
            Response::Prior(page) => self.prior_detail(&page, window, cx),
            Response::NoVault => {
                self.board = None;
                self.board_rev = self.board_rev.wrapping_add(1);
                if self.pending_work_jump.take().is_some() {
                    self.receipt =
                        Some("本区尚未初始化需求文档库，可在需求页新建或初始化。".into());
                }
            }
            Response::Ask(plan, path) => self.ask_vault(plan, path, true, window, cx),
            Response::Loaded(data, new) => {
                let workspace = data.book.workspace;
                if self.session.catalog.active != Some(workspace) {
                    return;
                }
                let mut b = if let Some(mut b) = self
                    .board
                    .take()
                    .filter(|b| b.data.book.workspace == workspace)
                {
                    let prev_wt = std::mem::take(&mut b.data.worktree_reqs);
                    let prev_tpl = std::mem::take(&mut b.data.template_worktrees);
                    b.current = b.current.or_else(|| data.book.selected.clone());
                    b.data = data;
                    if !b.data.worktrees_scanned {
                        b.data.worktree_reqs = prev_wt;
                        b.data.template_worktrees = prev_tpl;
                    }
                    b
                } else {
                    let search =
                        cx.new(|cx| InputState::new(window, cx).placeholder("标题、编号或标签"));
                    let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
                        if let Some(board) = &mut view.board
                            && board.search == source
                            && matches!(event, InputEvent::Change)
                        {
                            board.update(cx);
                            cx.notify();
                        }
                    });
                    let panes = cx.new(|_| ResizableState::default());
                    let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                    Board {
                        current: data.book.selected.clone(),
                        selected_worktree: None,
                        data,
                        search,
                        _changes: events,
                        scroll: UniformListScrollHandle::new(),
                        panes,
                        _sizing: sizing,
                        filter: Filter::All,
                        tag_filters: BTreeSet::new(),
                        tag_match_all: false,
                        available_tags: vec![],
                        entries: vec![],
                        tree_mode: true,
                        folded_dirs: BTreeSet::new(),
                        tree_rows: vec![],
                        form: None,
                        review: None,
                        changes: None,
                        repo: 0,
                    }
                };
                b.update(cx);
                self.board = Some(b);
                self.board_rev = self.board_rev.wrapping_add(1);
                if new {
                    self.edit_proposal(Proposal::new(workspace), window, cx)
                } else if let Some(jump) = self.pending_work_jump.take() {
                    self.apply_work_jump(jump, window, cx);
                }
            }
            Response::Changed(book, close) => {
                if let Some(b) = &mut self.board {
                    let changed = b.form.is_some();
                    b.form = None;
                    b.review = None;
                    b.current = book.selected.clone();
                    b.data.book = book;
                    if changed {
                        b.filter = Filter::All;
                        b.tag_filters.clear();
                        b.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    b.update(cx);
                }
                if close {
                    self.finish_saved_close(true, window, cx)
                } else {
                    self.focus_if_active(window, cx)
                }
            }
            Response::Verify(plan) => self.confirm_jobs(None, *plan, window, cx),
            Response::DeliveryPlan(plan) => self.confirm_delivery(*plan, window, cx),
            Response::Delivered(snapshot, panel, message) => {
                if let Some(b) = &mut self.board {
                    if b.data.book.workspace != snapshot.book.workspace {
                        return;
                    }
                    let prev_wt = std::mem::take(&mut b.data.worktree_reqs);
                    let prev_tpl = std::mem::take(&mut b.data.template_worktrees);
                    b.data = snapshot;
                    if !b.data.worktrees_scanned {
                        b.data.worktree_reqs = prev_wt;
                        b.data.template_worktrees = prev_tpl;
                    }
                    b.review = panel.map(Review::Delivery);
                    b.update(cx);
                }
                self.receipt = Some(message);
                self.focus_if_active(window, cx)
            }
            Response::Changes(result) => {
                if let Some(b) = &mut self.board {
                    b.changes = Some(changes::Panel::new(*result, window, cx));
                }
                self.focus_if_active(window, cx);
            }
            Response::Review(plan) => {
                if let Some(b) = &mut self.board {
                    b.review = Some(plan);
                    b.repo = 0;
                }
                self.focus_if_active(window, cx);
            }
            Response::Published(id, warning) => {
                self.board = None;
                self.board_rev = self.board_rev.wrapping_add(1);
                self.focus_if_active(window, cx);
                self.read_work(false, window, cx);
                let message = warning.map_or_else(
                    || format!("需求 {id} 已保存"),
                    |e| format!("需求 {id} 已保存，草稿列表未更新 · {e}"),
                );
                self.receipt = Some(message);
            }
        }
    }

    /// 仅经过登记的工作区能建立编辑会话。
    fn edit_proposal(&mut self, draft: Proposal, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing_work() {
            return;
        }
        let (Some(b), Some(profile)) = (&mut self.board, &self.session.profile) else {
            return;
        };
        if draft.workspace != profile.workspace.key {
            return;
        }
        match Form::new(draft, profile, window, cx) {
            Ok(form) => {
                if form.draft.action == Action::Create {
                    form.title.read(cx).focus_handle(cx).focus(window, cx)
                } else if form.draft.action == Action::Conclude {
                    form.body.read(cx).focus_handle(cx).focus(window, cx)
                } else {
                    window.focus(&self.focus, cx)
                }
                b.form = Some(form);
                self.error = None;
                self.receipt = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }

    /// 对已有主记录只能采用原文或提交有证据的只读结案。
    fn edit_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let draft = if let Some(draft) = b.draft() {
            Ok(draft.clone())
        } else if let Some(page) = b.page() {
            if let Some(existing) = b
                .data
                .book
                .drafts
                .values()
                .find(|d| d.action == Action::Adopt && d.id == page.document.key.id)
                .cloned()
            {
                let mut refreshed = existing;
                refreshed.base = Some(page.version.clone());
                Ok(refreshed)
            } else {
                Proposal::from_page(page)
            }
        } else {
            return;
        };
        match draft {
            Ok(draft) => self.edit_proposal(draft, window, cx),
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify()
            }
        }
    }

    /// 保存选择和草稿均采用相同用户数据版本。关窗请求等待回读成功才真正关闭。
    fn change_book(
        &mut self,
        book: Notebook,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        self.run("保存草稿与位置", None, window, cx, move |_| {
            Ok(Response::Changed(vault.save_notebook(book)?, close).outcome())
        });
    }

    /// 草稿可包含尚未写完的差量，不会在恢复时自动确认。
    pub(super) fn save_work_draft(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else {
            if close {
                self.finish_saved_close(true, window, cx);
            }
            return;
        };
        let mut book = b.data.book.clone();
        book.keep(form.capture(cx));
        self.change_book(book, close, window, cx);
    }

    /// 放弃动作只移除该份用户草稿，原始需求和其他草稿不受影响。
    fn discard_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else { return };
        let mut book = b.data.book.clone();
        book.drafts.remove(&form.draft.token);
        if book.selected == Some(Focus::Draft(form.draft.token)) {
            book.selected = None;
        }
        self.change_book(book, false, window, cx);
    }

    /// 切换需求写入 ID 和轮次，或直接切换至仅存于活跃工作树的需求。
    fn pick_work(&mut self, entry: ItemFocus, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing_work() {
            return;
        }
        match entry {
            ItemFocus::Worktree(id) => {
                if let Some(b) = &mut self.board {
                    b.current = None;
                    b.selected_worktree = Some(id);
                    b.form = None;
                    b.review = None;
                    b.changes = None;
                    b.locate();
                    cx.notify();
                }
            }
            ItemFocus::Saved(focus) => {
                let Some(b) = &mut self.board else { return };
                b.selected_worktree = None;
                let mut book = b.data.book.clone();
                book.selected = Some(focus);
                self.change_book(book, false, window, cx);
            }
        }
    }

    /// 方向键同鼠标选行，回车仅进入编辑，不能发布。
    pub(super) fn navigate_work(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.change_panel().is_some() && !self.busy() && !window.has_active_dialog(cx) {
            return self.navigate_changes(key, window, cx);
        }
        if self.busy() || self.editing_work() {
            return;
        }
        let Some(b) = &self.board else { return };
        let cur = b.active_focus();
        let Some(pos) = b
            .entries
            .iter()
            .position(|r| Some(&r.focus) == cur.as_ref())
        else {
            return;
        };
        let next = match key {
            "up" => pos.saturating_sub(1),
            "down" => pos + 1,
            "enter" => return self.edit_current(window, cx),
            _ => return,
        };
        if let Some(entry) = b.entries.get(next) {
            self.pick_work(entry.focus.clone(), window, cx)
        }
    }

    /// 真实重扫与需求级策略预览。未选仓的只读流程仅校验当前登记和规则版本。
    fn review_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(b), Ok(db)) = (&self.board, &self.registry) else {
            return;
        };
        let vault = b.data.vault.clone();
        let page = b.page().cloned();
        let draft = b.form.as_ref().map(|f| f.capture(cx));
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run("核对需求和仓库", None, window, cx, move |db| {
            let shelf = vault.refresh(None, false)?;
            let review = if let Some(draft) = draft {
                Review::Decide(Box::new(prepare_work(
                    &db,
                    &reader,
                    &vault,
                    &catalog,
                    &shelf.library,
                    draft,
                )?))
            } else {
                let page = page.ok_or_else(|| io::Error::other("请选择需求"))?;
                if !shelf
                    .library
                    .find(&page.document.key)
                    .is_some_and(|p| p.version == page.version)
                    || !vault.approved(&page)?
                {
                    return Err(io::Error::other("需求原文已变化或无确认记录，请重新核对"));
                }
                let work = page
                    .document
                    .project
                    .as_ref()
                    .ok_or_else(|| io::Error::other("请先立项"))?;
                Review::Inspect(Box::new(project_policy(&db, &reader, &catalog, work)?))
            };
            Ok(Response::Review(review).outcome())
        });
    }

    /// 只有确认按钮可以消费预览。主记录已写入而偏好保存失败时单独报告。
    fn publish_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (Some(b), Ok(db)) = (&mut self.board, &self.registry) else {
            return;
        };
        let Some(Review::Decide(plan)) = b.review.take() else {
            return;
        };
        let mut book = b.data.book.clone();
        let vault = b.data.vault.clone();
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run("复核并保存需求", None, window, cx, move |db| {
            let shelf = vault.refresh(None, false)?;
            let token = plan.draft().token;
            let page = confirm_work(&db, &reader, &vault, &catalog, &shelf.library, *plan)
                .map_err(|e| match e {
                    SaveError::Refused(e) => e,
                    SaveError::Conflict(_) => {
                        io::Error::other("磁盘原文已变化，保留草稿，请核对后重新预览")
                    }
                })?;
            let id = page.document.key.id.clone();
            book.drafts.remove(&token);
            book.selected = Some(Focus::Page(
                id.clone(),
                page.document.round.unwrap_or_default(),
            ));
            let warning = vault.save_notebook(book).err().map(|e| e.to_string());
            Ok(Response::Published(id, warning).outcome())
        });
    }
}
