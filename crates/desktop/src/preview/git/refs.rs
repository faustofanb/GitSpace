//! 引用导航。折叠目录只影响左栏，眼睛控制历史起点，单击工作树或分支定位对应最新提交。
use super::*;
use gitspace_domain::Head;
use gitspace_workspace::ActionRecord;
use gpui_kit::{ListAlignment, ListState, component::tooltip::Tooltip, list};

/// 默认左侧分组键与中文名称。
pub(in crate::preview) const DEFAULT_REF_GROUPS: &[(&str, &str)] = &[
    ("refs/heads/", "本地分支"),
    ("refs/remotes/", "远端"),
    ("refs/tags/", "标签"),
    ("trees/", "工作树"),
    ("stash/", "储藏"),
    ("log/", "引用日志"),
    ("recent/", "最近操作"),
];

/// 拖拽左侧顶层分组时的载荷。
#[derive(Clone)]
struct DragRefSection {
    key: String,
    label: String,
}

/// 拖拽分组时跟随指针的轻量预览。
struct DragRefSectionPreview {
    label: String,
}

impl Render for DragRefSectionPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .h(px(24.))
            .gap_1()
            .rounded(px(5.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(shell::elevated_bg(cx))
            .text_xs()
            .text_color(cx.theme().foreground)
            .child(self.label.clone())
    }
}

/// 关联工作树的结构化展示与交互元数据，避免依赖拼接字符串反推分支名。
#[derive(Clone)]
struct WorktreeMeta {
    path: PathBuf,
    branch: String,
    dir_name: String,
    is_template: bool,
    req: Option<(String, String)>,
    locked: bool,
    prunable: bool,
    /// 工作树当前检出指向的最新提交对象（来自 `refs/heads/<branch>` 或游离 HEAD）。
    tip_oid: Option<Oid>,
    /// 工作树检出本地分支时对应的完整引用名（`refs/heads/<branch>`），游离或无分支时为 `None`。
    ref_name: Option<String>,
}

/// 根据工作树占用记录的 HEAD 与当前引用列表解析其最新提交对象和完整引用名。
pub(super) fn resolve_worktree_tip(
    head: Option<&Head>,
    refs: &[gitspace_domain::history::Reference],
) -> (Option<Oid>, Option<String>) {
    match head {
        Some(Head::Branch(name)) => {
            let full = format!("refs/heads/{name}");
            let oid = refs
                .iter()
                .find(|r| r.name == full)
                .and_then(|r| r.commit.clone());
            (oid, Some(full))
        }
        Some(Head::Detached(sha)) => (Oid::parse(sha), None),
        None => (None, None),
    }
}

/// 判断给定引用名或选择器是否包含在当前历史查询范围内。
pub(super) fn ref_included_in_query(ref_name: &str, query: &Query) -> bool {
    if !ref_name.starts_with("refs/") {
        return query.anchors.iter().any(|a| a.name == ref_name);
    }
    if !query.excluded_ref_names.is_empty() {
        return !gitspace_workspace::ref_matches_exclusion(ref_name, &query.excluded_ref_names);
    }
    if query.anchors.is_empty() {
        return true;
    }
    query.anchors.iter().any(|a| a.name == ref_name)
}

/// 每个目录及叶子保留独立的完整路径，防止不同类型的同名引用互相覆盖。
pub(in crate::preview) struct TreeRow {
    label: String,
    hint: String,
    pub(super) key: String,
    icon: &'static str,
    depth: usize,
    count: Option<usize>,
    current: bool,
    pub(super) target: Option<Anchor>,
    worktree: Option<WorktreeMeta>,
    /// 本地分支相对上游跟踪分支的领先/落后提交数。
    ahead_behind: Option<(u64, u64)>,
    /// 本地分支上游跟踪引用是否已失效（`gone`）。
    upstream_gone: bool,
}

impl TreeRow {
    /// 默认只展开本地与当前分支路径，远端与日志按需展开。
    fn group(key: &str, label: &str, icon: &'static str, count: usize) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            icon,
            count: Some(count),
            depth: 0,
            current: false,
            hint: label.into(),
            target: None,
            worktree: None,
            ahead_behind: None,
            upstream_gone: false,
        }
    }

    /// 引用是否作为历史的显式入口。多个分支共用的祖先仍会保留。
    fn shown(&self, q: &Query) -> bool {
        self.target.as_ref().is_some_and(|a| {
            if !q.excluded_ref_names.is_empty() {
                self.key.starts_with("refs/")
                    && !gitspace_workspace::ref_matches_exclusion(&a.name, &q.excluded_ref_names)
            } else if q.anchors.is_empty() {
                self.key.starts_with("refs/")
            } else {
                q.anchors.contains(a)
            }
        })
    }
}

/// 按分组顺序、显隐与排序策略重组已生成的引用树，零 Git 开销即时生效。
pub(super) fn apply_tree_prefs(rows: Vec<TreeRow>, prefs: &WorkspaceUiState) -> Vec<TreeRow> {
    let mut sections: BTreeMap<String, Vec<TreeRow>> = BTreeMap::new();
    let mut current_key: Option<String> = None;
    for row in rows {
        if row.depth == 0 {
            let k = row.key.clone();
            current_key = Some(k.clone());
            sections.entry(k).or_default().push(row);
        } else if let Some(k) = &current_key {
            sections.entry(k.clone()).or_default().push(row);
        }
    }
    let sort_mode = prefs.git_ref_sort.as_str();
    for (key, group) in &mut sections {
        if key.starts_with("refs/") && group.len() > 1 {
            // 仅对同级无子目录的平铺叶子或子组按需重排（保持树形结构合法）。
            if sort_mode == "current_first" {
                let mut header = group.remove(0);
                // 若存在深度 1 的当前分支，仅把该完整子树提前到本组顶部。
                let mut blocks: Vec<(bool, String, Vec<TreeRow>)> = vec![];
                for item in std::mem::take(group) {
                    if item.depth == 1 {
                        blocks.push((item.current, item.label.clone(), vec![item]));
                    } else if let Some(last) = blocks.last_mut() {
                        last.0 |= item.current;
                        last.2.push(item);
                    }
                }
                blocks.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                group.push(std::mem::replace(
                    &mut header,
                    TreeRow::group("", "", "folder", 0),
                ));
                for (_, _, mut items) in blocks {
                    group.append(&mut items);
                }
            } else if sort_mode == "name_desc" {
                let header = group.remove(0);
                let mut blocks: Vec<(String, Vec<TreeRow>)> = vec![];
                for item in std::mem::take(group) {
                    if item.depth == 1 {
                        blocks.push((item.label.clone(), vec![item]));
                    } else if let Some(last) = blocks.last_mut() {
                        last.1.push(item);
                    }
                }
                blocks.sort_by(|a, b| b.0.cmp(&a.0));
                group.push(header);
                for (_, mut items) in blocks {
                    group.append(&mut items);
                }
            }
        }
    }
    let mut ordered_keys: Vec<String> = vec![];
    for k in &prefs.git_ref_order {
        if sections.contains_key(k) && !ordered_keys.contains(k) {
            ordered_keys.push(k.clone());
        }
    }
    for (k, _) in DEFAULT_REF_GROUPS {
        let key = (*k).to_owned();
        if sections.contains_key(&key) && !ordered_keys.contains(&key) {
            ordered_keys.push(key);
        }
    }
    for k in sections.keys() {
        if !ordered_keys.contains(k) {
            ordered_keys.push(k.clone());
        }
    }
    let mut out = Vec::new();
    for k in ordered_keys {
        if prefs.git_ref_hidden.contains(&k) {
            continue;
        }
        if let Some(mut group) = sections.remove(&k) {
            out.append(&mut group);
        }
    }
    out
}

/// 按真实的斜杠分段组织本地、远端与标签并应用用户分组排序与显隐设置。
pub(super) fn tree_with_prefs(
    h: &History,
    records: Vec<ActionRecord>,
    prefs: &WorkspaceUiState,
) -> Vec<TreeRow> {
    apply_tree_prefs(tree(h, records), prefs)
}

/// 按真实的斜杠分段组织本地、远端与标签，按名称排序，与引用角色及业务命名无关。
pub(super) fn tree(h: &History, records: Vec<ActionRecord>) -> Vec<TreeRow> {
    let mut rows = vec![];
    for (prefix, name, icon) in [
        ("refs/heads/", "本地分支", "git-branch"),
        ("refs/remotes/", "远端", "cloud"),
        ("refs/tags/", "标签", "tag"),
    ] {
        let mut entries = BTreeMap::new();
        let mut count = 0;
        for r in h.refs.iter().filter(|r| r.name.starts_with(prefix)) {
            count += 1;
            let current =
                prefix == "refs/heads/" && matches!(&h.head, Head::Branch(b) if b == r.short());
            let mut key = prefix.to_owned();
            let mut path = r.short().split('/').peekable();
            let mut depth = 1;
            while let Some(part) = path.next() {
                key.push_str(part);
                if path.peek().is_some() {
                    key.push('/');
                    let group = entries.entry(key.clone()).or_insert_with(|| {
                        let mut row = TreeRow::group(&key, part, "folder", 0);
                        row.depth = depth;
                        row.hint = key.clone();
                        row
                    });
                    group.current |= current;
                    *group.count.get_or_insert(0) += 1;
                } else {
                    let upstream = r
                        .symbolic
                        .as_ref()
                        .or(r.upstream.as_ref())
                        .map(|s| {
                            if r.upstream_gone {
                                format!("\n→ {s}（上游已删除）")
                            } else if let Some((a, b)) = r.ahead_behind {
                                format!("\n→ {s}（↑{a} ↓{b}）")
                            } else {
                                format!("\n→ {s}")
                            }
                        })
                        .unwrap_or_default();
                    entries.insert(
                        key.clone(),
                        TreeRow {
                            label: part.into(),
                            key: r.name.clone(),
                            depth,
                            current,
                            count: None,
                            hint: format!("{}{}\n{}", r.name, upstream, r.oid.as_str()),
                            icon: if current { "check" } else { icon },
                            target: r.commit.clone().map(|oid| Anchor {
                                name: r.name.clone(),
                                oid,
                            }),
                            worktree: None,
                            ahead_behind: if prefix == "refs/heads/" {
                                r.ahead_behind
                            } else {
                                None
                            },
                            upstream_gone: prefix == "refs/heads/" && r.upstream_gone,
                        },
                    );
                }
                depth += 1;
            }
        }
        rows.push(TreeRow::group(prefix, name, icon, count));
        rows.extend(entries.into_values());
    }
    rows.push(TreeRow::group(
        "trees/",
        "工作树",
        "panels-top-left",
        h.occupied.len(),
    ));
    for (i, t) in h.occupied.iter().enumerate() {
        let branch = t
            .head
            .as_ref()
            .map(head)
            .unwrap_or_else(|| "分离 HEAD".into());
        let dir_name = t
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("工作树")
            .to_owned();
        let state = if t.prunable {
            "待核实"
        } else if t.locked {
            "锁定"
        } else {
            "占用"
        };
        let is_template = super::commands::is_template_worktree_path(&t.path);
        let req = if is_template {
            None
        } else {
            super::super::work::extract_req_from_worktree(&branch, &t.path)
        };
        let search_label = if is_template {
            format!("模板 {branch}")
        } else if let Some((id, title)) = &req {
            format!("{id} {title} {branch} {dir_name}")
        } else {
            format!("{dir_name} {branch}")
        };
        let (tip_oid, ref_name) = resolve_worktree_tip(t.head.as_ref(), &h.refs);
        let hint = if let Some(oid) = &tip_oid {
            format!(
                "分支：{branch}\n提交：{}\n路径：{}\n状态：{state}",
                oid.short(),
                t.path.display()
            )
        } else {
            format!("分支：{branch}\n路径：{}\n状态：{state}", t.path.display())
        };
        rows.push(TreeRow {
            key: format!("trees/{i}"),
            label: search_label,
            hint,
            icon: "folder-git-2",
            depth: 1,
            target: None,
            current: false,
            count: None,
            worktree: Some(WorktreeMeta {
                path: t.path.clone(),
                branch,
                dir_name,
                is_template,
                req,
                locked: t.locked,
                prunable: t.prunable,
                tip_oid,
                ref_name,
            }),
            ahead_behind: None,
            upstream_gone: false,
        });
    }
    for (key, name, icon, logs) in [
        ("stash/", "储藏", "archive", &h.stashes),
        ("log/", "引用日志", "clock-arrow-left", &h.reflog),
    ] {
        rows.push(TreeRow::group(key, name, icon, logs.len()));
        for r in logs {
            rows.push(TreeRow {
                key: format!("{key}{}", r.selector),
                label: format!("{}  {}", r.selector, r.subject),
                hint: format!("{}   {}\n{}", r.oid.as_str(), r.time, r.subject),
                icon,
                depth: 1,
                current: false,
                count: None,
                target: Some(Anchor {
                    name: r.selector.clone(),
                    oid: r.oid.clone(),
                }),
                worktree: None,
                ahead_behind: None,
                upstream_gone: false,
            });
        }
    }
    if !records.is_empty() {
        let pending = records.iter().filter(|r| r.pending).count();
        let mut group = vec![TreeRow::group(
            "recent/",
            &format!("最近操作 · 待核 {pending}"),
            "receipt",
            records.len(),
        )];
        for (i, r) in records.into_iter().enumerate() {
            group.push(TreeRow {
                key: format!("recent/{i}"),
                label: r.title,
                hint: r.detail,
                depth: 1,
                icon: if r.pending {
                    "circle-alert"
                } else {
                    "circle-check"
                },
                count: None,
                target: None,
                current: false,
                worktree: None,
                ahead_behind: None,
                upstream_gone: false,
            });
        }
        if pending > 0 {
            group.append(&mut rows);
            return group;
        }
        rows.extend(group);
    }
    rows
}

/// 左侧引用栏缓存后的单行只读快照，避免滚动或悬停时重复扫描树与需求库。
#[derive(Clone)]
struct RowSnap {
    idx: usize,
    label: String,
    hint: String,
    key: String,
    icon: &'static str,
    depth: usize,
    count: Option<usize>,
    current: bool,
    folded: bool,
    shown: bool,
    selected: bool,
    focused: bool,
    has_group_targets: bool,
    target: Option<Anchor>,
    worktree: Option<WorktreeMeta>,
    ahead_behind: Option<(u64, u64)>,
    upstream_gone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NavSnapsKey {
    tree_version: u64,
    nav_version: u64,
    query_key: String,
    focused_ref_key: Option<String>,
    searching: bool,
    board_rev: u64,
}

struct NavSnapsCache {
    key: NavSnapsKey,
    snaps: Arc<Vec<RowSnap>>,
}

/// 导航只持有一份可见索引。折叠与搜索互不破坏对方状态。
pub(in crate::preview) struct Navigator {
    search: Entity<InputState>,
    _events: Subscription,
    folded: BTreeSet<String>,
    visible: Vec<usize>,
    scroll: ListState,
    version: u64,
    snaps_cache: std::cell::RefCell<Option<NavSnapsCache>>,
}

impl Navigator {
    /// 只在首次进入检出位置设置默认折叠，自动露出当前分支。
    pub(super) fn new(
        tree: &[TreeRow],
        w: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(w, cx).placeholder("过滤分支、标签、日志"));
        let events = cx.subscribe(&search, |v, src, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(p) = &mut v.git
                && src == p.nav.search
            {
                p.nav.filter(&p.tree, cx);
                p.nav.scroll.scroll_to_reveal_item(0);
                cx.notify();
            }
        });
        let folded = tree
            .iter()
            .filter(|r| {
                r.count.is_some()
                    && !r.current
                    && !matches!(r.key.as_str(), "refs/heads/" | "recent/")
            })
            .map(|r| r.key.clone())
            .collect();
        Self {
            search,
            _events: events,
            folded,
            visible: vec![],
            scroll: ListState::new(0, ListAlignment::Top, px(200.)),
            version: 0,
            snaps_cache: std::cell::RefCell::new(None),
        }
    }

    /// 检索时直接展开命中叶子的祖先，清空搜索复原手工折叠状态。
    pub(super) fn filter(&mut self, tree: &[TreeRow], cx: &App) {
        let q = self.search.read(cx).value().trim().to_lowercase();
        self.visible.clear();
        let mut chain = vec![];
        for (i, r) in tree.iter().enumerate() {
            chain.truncate(r.depth);
            if q.is_empty() {
                if chain
                    .iter()
                    .all(|&j: &usize| !self.folded.contains(&tree[j].key))
                {
                    self.visible.push(i);
                }
            } else if r.count.is_none()
                && [&r.hint, &r.label, &r.key]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&q))
            {
                self.visible.extend(&chain);
                self.visible.push(i);
            }
            if r.count.is_some() {
                chain.push(i);
            }
        }
        if !q.is_empty() {
            self.visible.sort_unstable();
            self.visible.dedup();
        }
        self.version = self.version.wrapping_add(1);
        self.scroll.reset(self.visible.len());
    }
}

impl WorkspacePreview {
    /// 单独查看指定引用锚点的历史视图（保留原右键/显式筛选语义）。
    fn isolate_ref_anchor(&mut self, anchor: Anchor, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let mut query = p.query.clone();
        query.excluded_ref_names.clear();
        query.pending_anchor_names.clear();
        query.anchors = vec![anchor.clone()];
        query.limit = self.default_page_size();
        self.save_git_ref_filter(&query.checkout, vec![anchor.name], BTreeSet::new(), cx);
        self.open_git(query, w, cx);
    }

    /// 单击工作树行时在右侧提交历史中定位其最新提交。
    fn locate_worktree_commit(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some(r) = p.tree.get(index) else { return };
        let Some(wt) = &r.worktree else { return };
        let label = if wt.is_template {
            format!("模板 {}", wt.branch)
        } else if let Some((id, _)) = &wt.req {
            format!("{id} ({})", wt.branch)
        } else {
            wt.branch.clone()
        };
        let Some(tip_oid) = wt.tip_oid.clone() else {
            self.receipt = Some(format!("工作树「{label}」尚无提交记录，无法定位"));
            cx.notify();
            return;
        };
        let row_key = r.key.clone();
        let anchor = wt.ref_name.clone().map(|name| Anchor {
            name,
            oid: tip_oid.clone(),
        });
        self.locate_ref_commit(row_key, tip_oid, anchor, label, w, cx);
    }

    /// 单击分支/远端/标签/储藏/引用日志行时在右侧提交历史中定位其最新提交。
    fn locate_tree_ref_commit(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some(r) = p.tree.get(index) else { return };
        let Some(anchor) = r.target.clone() else {
            return;
        };
        let row_key = r.key.clone();
        let label = r.label.clone();
        self.locate_ref_commit(row_key, anchor.oid.clone(), Some(anchor), label, w, cx);
    }

    /// 只改变查询视角，不执行 checkout。默认全选下隐藏分支走黑名单模式，后续新分支仍默认可见。
    fn select_ref(&mut self, index: usize, toggle: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some(r) = p.tree.get(index) else { return };
        let mut query = p.query.clone();
        if !toggle {
            let Some(a) = r.target.clone() else { return };
            self.isolate_ref_anchor(a, w, cx);
            return;
        }
        let targets = if r.count.is_some() {
            p.tree
                .iter()
                .filter(|x| x.key.starts_with(&r.key))
                .filter_map(|x| x.target.clone())
                .collect::<Vec<_>>()
        } else {
            r.target.clone().into_iter().collect()
        };
        if targets.is_empty() {
            return;
        }
        let members = targets
            .iter()
            .map(|a| a.name.as_str())
            .collect::<BTreeSet<_>>();
        let use_blacklist = !query.excluded_ref_names.is_empty()
            || (query.anchors.is_empty() && r.key.starts_with("refs/"));
        if use_blacklist {
            let is_prefix_folder =
                r.count.is_some() && r.key.starts_with("refs/") && r.key.ends_with('/');
            if is_prefix_folder {
                let prefix = r.key.clone();
                let hidden_by_parent = query.excluded_ref_names.iter().any(|rule| {
                    rule != &prefix && prefix.starts_with(rule.as_str()) && rule.ends_with('/')
                });
                if hidden_by_parent {
                    cx.emit(WorkspaceEvent::Notify {
                        level: spatial::NotifyLevel::Info,
                        title: "目录受上级规则隐藏".into(),
                        message:
                            "请点击上级目录的眼睛图标，或在「设置 → Git」中调整工作区隐藏规则。"
                                .into(),
                        action: spatial::NotifyAction::None,
                    });
                    return;
                }
                let currently_hidden = query.excluded_ref_names.contains(&prefix);
                if currently_hidden {
                    query
                        .excluded_ref_names
                        .retain(|rule| rule != &prefix && !rule.starts_with(&prefix));
                    self.ui_state
                        .git_workspace_hidden_ref_rules
                        .retain(|rule| rule != &prefix && !rule.starts_with(&prefix));
                } else {
                    query
                        .excluded_ref_names
                        .retain(|rule| !rule.starts_with(&prefix));
                    query.excluded_ref_names.insert(prefix);
                }
            } else {
                let ref_members: Vec<String> = members
                    .into_iter()
                    .filter(|name| name.starts_with("refs/"))
                    .map(str::to_owned)
                    .collect();
                if ref_members.is_empty() {
                    return;
                }
                let hidden_by_prefix = ref_members.iter().any(|name| {
                    !query.excluded_ref_names.contains(name)
                        && gitspace_workspace::ref_matches_exclusion(
                            name,
                            &query.excluded_ref_names,
                        )
                });
                if hidden_by_prefix {
                    cx.emit(WorkspaceEvent::Notify {
                        level: spatial::NotifyLevel::Info,
                        title: "分支受目录规则隐藏".into(),
                        message:
                            "请点击所在目录的眼睛图标，或在「设置 → Git」中调整工作区隐藏规则。"
                                .into(),
                        action: spatial::NotifyAction::None,
                    });
                    return;
                }
                let all_hidden = ref_members
                    .iter()
                    .all(|name| query.excluded_ref_names.contains(name));
                if all_hidden {
                    for name in &ref_members {
                        query.excluded_ref_names.remove(name);
                    }
                    self.ui_state
                        .git_workspace_hidden_ref_rules
                        .retain(|rule| !ref_members.contains(rule));
                } else {
                    for name in &ref_members {
                        query.excluded_ref_names.insert(name.clone());
                    }
                }
            }
            let any_visible = p.tree.iter().any(|x| {
                x.key.starts_with("refs/")
                    && x.target.as_ref().is_some_and(|a| {
                        !gitspace_workspace::ref_matches_exclusion(
                            &a.name,
                            &query.excluded_ref_names,
                        )
                    })
            });
            if !any_visible {
                cx.emit(WorkspaceEvent::Notify {
                    level: spatial::NotifyLevel::Warning,
                    title: "需保留至少一个可见引用".into(),
                    message: "已保留当前分支显隐筛选。".into(),
                    action: spatial::NotifyAction::None,
                });
                cx.notify();
                return;
            }
            query.anchors.clear();
            query.pending_anchor_names.clear();
            query.limit = self.default_page_size();
            let excluded = query.excluded_ref_names.clone();
            self.save_git_ref_filter(&query.checkout, Vec::new(), excluded, cx);
            self.open_git(query.for_refresh(), w, cx);
            return;
        }
        if query.anchors.is_empty() {
            query.anchors = p
                .tree
                .iter()
                .filter(|x| x.shown(&p.query))
                .filter_map(|x| x.target.clone())
                .collect();
        }
        let mut selected = query
            .anchors
            .iter()
            .map(|a| a.name.clone())
            .collect::<BTreeSet<_>>();
        if members.iter().all(|name| selected.contains(*name)) {
            query.anchors.retain(|a| !members.contains(a.name.as_str()));
        } else {
            query.anchors.extend(
                targets
                    .into_iter()
                    .filter(|a| selected.insert(a.name.clone())),
            );
        }
        query.pending_anchor_names.clear();
        query.excluded_ref_names.clear();
        query.limit = self.default_page_size();
        let names = query.anchors.iter().map(|a| a.name.clone()).collect();
        self.save_git_ref_filter(&query.checkout, names, BTreeSet::new(), cx);
        self.open_git(query, w, cx);
    }

    /// 定位当前分支时展开左侧相应路径，并同步在右侧历史中定位当前 HEAD 提交。
    pub(super) fn locate_head(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let head_target = {
            let Some(p) = &mut self.git else { return };
            p.nav.search.update(cx, |s, cx| s.set_value("", w, cx));
            for r in p
                .tree
                .iter()
                .filter(|r| r.current || r.key == "refs/heads/")
            {
                p.nav.folded.remove(&r.key);
            }
            p.nav.filter(&p.tree, cx);
            if let Some(at) = p
                .nav
                .visible
                .iter()
                .position(|i| p.tree[*i].current && p.tree[*i].count.is_none())
            {
                p.nav.scroll.scroll_to_reveal_item(at);
            }
            let head_row = p.tree.iter().find(|r| r.current && r.count.is_none());
            p.snapshot.oid.clone().map(|oid| {
                let key = head_row.map(|r| r.key.clone()).unwrap_or_default();
                let anchor = head_row.and_then(|r| r.target.clone());
                (key, oid, anchor)
            })
        };
        if let Some((key, oid, anchor)) = head_target {
            self.locate_ref_commit(key, oid, anchor, "当前 HEAD".into(), w, cx);
            return;
        }
        cx.notify();
    }

    /// 占用和操作收据只提供详情，不能作为分支切换或 Git 写操作的输入。
    pub(super) fn reference_bar(
        &self,
        p: &GitPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.git_busy();
        let refs_pane_focused = p.layout.refs_focus.is_focused(window);
        let refs_sel_bg = if refs_pane_focused {
            cx.theme().list_active
        } else {
            crate::themes::list_active_unfocused(cx)
        };
        let refs_focus_cb = p.layout.refs_focus.clone();
        let all = p.query.anchors.is_empty() && p.query.excluded_ref_names.is_empty();
        let mut q = p.query.clone();
        q.anchors.clear();
        q.pending_anchor_names.clear();
        q.excluded_ref_names.clear();
        q.limit = self.default_page_size();
        let q_reset = q.clone();
        let searching = !p.nav.search.read(cx).value().trim().is_empty();
        let collapse = p
            .tree
            .iter()
            .any(|r| r.count.is_some() && !p.nav.folded.contains(&r.key));
        let title = if !p.query.excluded_ref_names.is_empty() {
            format!("已隐藏 {}", p.query.excluded_ref_names.len())
        } else if all {
            "所有引用".to_owned()
        } else {
            format!("已选 {}", p.query.anchors.len())
        };
        let owner_bar = cx.weak_entity();
        let current_sort = self.ui_state.git_ref_sort.clone();
        let hidden_now = self.ui_state.git_ref_hidden.clone();
        let wrap_wt = self.ui_state.git_worktree_wrap;
        let v_ws_count = self.ui_state.git_workspace_hidden_ref_rules.len();
        let owner_wrap = owner_bar.clone();
        let bar = shell::toolbar(cx)
            .px_2()
            .gap_1()
            .child(
                Button::new("all-refs")
                    .small()
                    .ghost()
                    .label(title)
                    .tooltip("重置为所有引用 · 单击工作树或分支定位最新提交，眼睛可显隐分支")
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.save_git_ref_filter(&q.checkout, Vec::new(), BTreeSet::new(), cx);
                        v.open_git(q.clone(), w, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("ref-panel-prefs")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("sliders-horizontal").size(px(14.)))
                    .tooltip("分栏排序与显隐（可拖拽分组标题排序）")
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.label("排序方式");
                        for (mode, label) in [
                            ("", "默认（按名称升序）"),
                            ("current_first", "当前分支置顶"),
                            ("name_desc", "按名称降序"),
                        ] {
                            let o = owner_bar.clone();
                            let m = mode.to_owned();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(current_sort == mode)
                                    .on_click(move |_, _, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.ui_state.git_ref_sort = m.clone();
                                            v.persist_ui_state(cx);
                                            v.rebuild_ref_tree(cx);
                                        });
                                    }),
                            );
                        }
                        menu = menu.separator().label("显示分组");
                        for (key, label) in DEFAULT_REF_GROUPS {
                            let o = owner_bar.clone();
                            let k = (*key).to_owned();
                            let visible = !hidden_now.contains(&k);
                            menu = menu.item(PopupMenuItem::new(*label).checked(visible).on_click(
                                move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(pos) =
                                            v.ui_state.git_ref_hidden.iter().position(|x| x == &k)
                                        {
                                            v.ui_state.git_ref_hidden.remove(pos);
                                        } else {
                                            v.ui_state.git_ref_hidden.push(k.clone());
                                        }
                                        v.persist_ui_state(cx);
                                        v.rebuild_ref_tree(cx);
                                    });
                                },
                            ));
                        }
                        let o_wrap = owner_wrap.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new("工作树名称换行")
                                .checked(wrap_wt)
                                .on_click(move |_, _, cx| {
                                    let _ = o_wrap.update(cx, |v, cx| {
                                        v.ui_state.git_worktree_wrap =
                                            !v.ui_state.git_worktree_wrap;
                                        v.persist_ui_state(cx);
                                        cx.notify();
                                    });
                                }),
                        );
                        let ws_rule_count = v_ws_count;
                        let o_promote = owner_bar.clone();
                        let o_clear_ws = owner_bar.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new("将当前分支显隐保存为工作区默认")
                                .icon(shell::menu_icon("copy"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_promote.update(cx, |v, cx| {
                                        v.promote_ref_filter_to_workspace(w, cx);
                                    });
                                }),
                        );
                        if ws_rule_count > 0 {
                            menu = menu.item(
                                PopupMenuItem::new(format!(
                                    "清空工作区默认隐藏规则（{ws_rule_count}）"
                                ))
                                .icon(shell::menu_icon("eye"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_clear_ws.update(cx, |v, cx| {
                                        v.clear_workspace_hidden_ref_rules(w, cx);
                                    });
                                }),
                            );
                        }
                        let o_reset = owner_bar.clone();
                        menu.separator().item(
                            PopupMenuItem::new("恢复默认顺序与显示")
                                .icon(shell::menu_icon("rotate-ccw"))
                                .on_click(move |_, _, cx| {
                                    let _ = o_reset.update(cx, |v, cx| {
                                        v.ui_state.git_ref_order.clear();
                                        v.ui_state.git_ref_hidden.clear();
                                        v.ui_state.git_ref_sort.clear();
                                        v.persist_ui_state(cx);
                                        v.rebuild_ref_tree(cx);
                                    });
                                }),
                        )
                    }),
            )
            .child(
                shell::tool("locate-head", "locate-fixed", "定位当前检出分支")
                    .disabled(!p.tree.iter().any(|r| r.current))
                    .on_click(cx.listener(|v, _, w, cx| v.locate_head(w, cx))),
            )
            .child(
                shell::tool(
                    "fold-refs",
                    if collapse {
                        "chevrons-down-up"
                    } else {
                        "chevrons-up-down"
                    },
                    "全部折叠或展开",
                )
                .disabled(searching)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(p) = &mut v.git {
                        p.nav.folded = p
                            .tree
                            .iter()
                            .filter(|r| collapse && r.count.is_some())
                            .map(|r| r.key.clone())
                            .collect();
                        p.nav.filter(&p.tree, cx);
                        cx.notify();
                    }
                })),
            );
        let filter_pres = shell::presence_normal("git-ref-filter-pres", !all, window, cx);
        let filter_label = if !p.query.excluded_ref_names.is_empty() {
            format!("已隐藏 {} 个引用", p.query.excluded_ref_names.len())
        } else if !all {
            format!("已选 {} 个引用", p.query.anchors.len())
        } else {
            "正在恢复全部引用…".to_owned()
        };
        let panel = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(shell::pane_bg(cx))
            .child(bar)
            .child(
                div().flex_shrink_0().p_2().child(
                    Input::new(&p.nav.search)
                        .small()
                        .prefix(shell::icon("search"))
                        .cleanable(true),
                ),
            )
            .when(filter_pres.should_render(), |v| {
                let t = cx.theme();
                let banner = h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .bg(t.primary.opacity(0.08))
                    .border_y_1()
                    .border_color(t.primary.opacity(0.22))
                    .text_size(crate::themes::type_scale(cx).caption)
                    .text_color(t.primary)
                    .child(shell::icon("eye-off").size(px(11.)).flex_shrink_0())
                    .child(div().flex_1().min_w_0().truncate().child(filter_label))
                    .child(
                        Button::new("clear-ref-filter")
                            .xsmall()
                            .ghost()
                            .label("恢复全部")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.save_git_ref_filter(
                                    &q_reset.checkout,
                                    Vec::new(),
                                    BTreeSet::new(),
                                    cx,
                                );
                                v.open_git(q_reset.clone(), w, cx);
                            })),
                    )
                    .into_any_element();
                v.child(shell::motion_reveal(
                    "git-ref-filter-rev",
                    filter_pres.progress,
                    banner,
                ))
            });
        if p.nav.visible.is_empty() {
            return panel.child(shell::empty(
                "search",
                "没有匹配的引用",
                "可按路径、分支或对象号过滤。",
                cx,
            ));
        }
        let cache_key = NavSnapsKey {
            tree_version: p.tree_version,
            nav_version: p.nav.version,
            query_key: format!("{}:{}", p.query.dedup_anchor_key(), p.query.anchors.len()),
            focused_ref_key: p.focused_ref_key.clone(),
            searching,
            board_rev: self.board_rev,
        };
        let cached_snaps = p
            .nav
            .snaps_cache
            .borrow()
            .as_ref()
            .filter(|c| c.key == cache_key)
            .map(|c| c.snaps.clone());
        let snaps: Arc<Vec<RowSnap>> = if let Some(hit) = cached_snaps {
            hit
        } else {
            let in_whitelist = !p.query.anchors.is_empty() && p.query.excluded_ref_names.is_empty();
            let board_titles: std::collections::HashMap<&str, String> = self
                .board
                .as_ref()
                .map(|b| {
                    b.pages()
                        .filter_map(|pg| {
                            let first = pg
                                .document
                                .title
                                .lines()
                                .next()
                                .unwrap_or(&pg.document.title)
                                .trim()
                                .to_owned();
                            (!first.is_empty()).then_some((pg.document.key.id.as_str(), first))
                        })
                        .collect()
                })
                .unwrap_or_default();
            // 单次 O(T) 自底向上聚合各分组的可见性与可切换目标标记，替代 O(|V|×|T|) 嵌套扫描。
            let n = p.tree.len();
            let mut group_visible = vec![false; n];
            let mut has_group_targets = vec![false; n];
            let mut stack: Vec<(usize, bool, bool)> = Vec::new();
            for i in (0..n).rev() {
                let r = &p.tree[i];
                if r.count.is_none() {
                    let leaf_vis = r.shown(&p.query);
                    let leaf_has_target = r.target.is_some();
                    stack.push((r.depth, leaf_vis, leaf_has_target));
                } else {
                    let mut any_vis = false;
                    let mut any_target = false;
                    while let Some(&(d, v, t)) = stack.last() {
                        if d <= r.depth {
                            break;
                        }
                        stack.pop();
                        any_vis |= v;
                        any_target |= t;
                    }
                    group_visible[i] = if all { true } else { any_vis };
                    has_group_targets[i] = r.count.is_some_and(|c| {
                        c > 0 && r.key.starts_with("refs/") && !searching && any_target
                    });
                    stack.push((r.depth, any_vis, any_target));
                }
            }
            let built: Arc<Vec<RowSnap>> = Arc::new(
                p.nav
                    .visible
                    .iter()
                    .filter_map(|&i| {
                        let r = p.tree.get(i)?;
                        let shown = r.shown(&p.query);
                        let focused = p.focused_ref_key.as_deref() == Some(r.key.as_str());
                        let selected = focused || (shown && in_whitelist);
                        let folded = !searching && p.nav.folded.contains(&r.key);
                        let worktree = r.worktree.clone().map(|mut wt| {
                            if let Some((ref id, ref mut title)) = wt.req
                                && let Some(first) = board_titles.get(id.as_str())
                            {
                                *title = first.clone();
                            }
                            wt
                        });
                        Some(RowSnap {
                            idx: i,
                            label: r.label.clone(),
                            hint: r.hint.clone(),
                            key: r.key.clone(),
                            icon: r.icon,
                            depth: r.depth,
                            count: r.count,
                            current: r.current,
                            folded,
                            shown: if r.count.is_some() {
                                group_visible[i]
                            } else {
                                shown
                            },
                            selected,
                            focused,
                            has_group_targets: has_group_targets[i],
                            target: r.target.clone(),
                            worktree,
                            ahead_behind: r.ahead_behind,
                            upstream_gone: r.upstream_gone,
                        })
                    })
                    .collect(),
            );
            *p.nav.snaps_cache.borrow_mut() = Some(NavSnapsCache {
                key: cache_key,
                snaps: built.clone(),
            });
            built
        };
        let owner_list = cx.weak_entity();
        let ticket = self.ticket;
        let state = p.nav.scroll.clone();
        let cur_wt_abs = self.git_checkout_root();
        let primary_wt_abs = self.session.profile.as_ref().and_then(|prof| {
            prof.repositories
                .iter()
                .find(|co| co.repo == p.snapshot.checkout.repo)
                .map(|co| gitspace_workspace::resolve_checkout_dir(&prof.workspace.root.path, co))
        });
        let ws_hidden_set: Arc<BTreeSet<String>> = Arc::new(
            self.ui_state
                .git_workspace_hidden_ref_rules
                .iter()
                .cloned()
                .collect(),
        );
        panel.child(
            list(state, move |n, _, cx| {
                let Some(r) = snaps.get(n) else {
                    return div().into_any_element();
                };
                let i = r.idx;
                let indent = 6. + r.depth.min(4) as f32 * 12.;
                let hint = r.hint.clone();
                let is_wt = r.worktree.is_some();
                let is_tpl_wt = r.worktree.as_ref().is_some_and(|w| w.is_template);
                let row = h_flex()
                    .id(("ref", i))
                    .w_full()
                    .when(is_wt && !is_tpl_wt, |e| {
                        e.min_h(px(40.)).py_1p5().items_start()
                    })
                    .when(!is_wt || is_tpl_wt, |e| e.h(px(28.)).items_center())
                    .rounded(px(5.))
                    .gap_1()
                    .pl(px(indent))
                    .pr_1()
                    .text_size(crate::themes::type_scale(cx).compact);
                if let Some(count) = r.count {
                    let folded = r.folded;
                    let visible = r.shown;
                    let section_key = r.key.clone();
                    let section_label = r.label.clone();
                    let is_top = r.depth == 0;
                    let owner_eye = owner_list.clone();
                    let owner_fold = owner_list.clone();
                    let owner_sec = owner_list.clone();
                    let owner_drop = owner_list.clone();
                    let fold_key = section_key.clone();
                    let g = row
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            shell::icon(if folded {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            })
                            .size(px(13.)),
                        )
                        .child(
                            shell::icon(if folded || r.depth == 0 {
                                r.icon
                            } else {
                                "folder-open"
                            })
                            .size(px(15.)),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(r.label.clone()))
                        .child(shell::count_badge(count, cx))
                        .when(r.key == "trees/", |e| {
                            let o_add = owner_eye.clone();
                            let o_prune = owner_eye.clone();
                            e.child(
                                Button::new("wt-add-btn")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("plus").size(px(13.)))
                                    .tooltip("创建工作树")
                                    .on_click(move |_, w, cx| {
                                        cx.stop_propagation();
                                        let _ = o_add.update(cx, |v, cx| {
                                            v.choose_action(
                                                GitAction::WorktreeAdd,
                                                None,
                                                None,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .child(
                                Button::new("wt-prune-btn")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("trash").size(px(12.)))
                                    .tooltip("清理失效工作树")
                                    .on_click(move |_, w, cx| {
                                        cx.stop_propagation();
                                        let _ = o_prune.update(cx, |v, cx| {
                                            v.choose_action(
                                                GitAction::WorktreePrune,
                                                None,
                                                None,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                        })
                        .when(r.has_group_targets, |e| {
                            let o = owner_eye.clone();
                            e.child(
                                Button::new(("show-group", i))
                                    .xsmall()
                                    .ghost()
                                    .disabled(busy)
                                    .icon(
                                        shell::icon(if visible { "eye" } else { "eye-off" })
                                            .size(px(14.)),
                                    )
                                    .tooltip("显示整组或从历史移除整组，最后一组移除后恢复全部")
                                    .on_click(move |_, w, cx| {
                                        cx.stop_propagation();
                                        let _ = o.update(cx, |v, cx| {
                                            v.select_ref(i, true, w, cx);
                                        });
                                    }),
                            )
                        })
                        .when(!searching && count > 0, |e| {
                            let o = owner_fold.clone();
                            let key = fold_key.clone();
                            e.cursor_pointer()
                                .hover(|s| s.bg(cx.theme().list_hover))
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(p) = &mut v.git {
                                            if !p.nav.folded.remove(&key) {
                                                p.nav.folded.insert(key.clone());
                                            }
                                            p.nav.filter(&p.tree, cx);
                                            cx.notify();
                                        }
                                    });
                                })
                        });
                    if is_top && !searching {
                        let drag_key = section_key.clone();
                        let drag_label = section_label.clone();
                        let drop_key = section_key.clone();
                        let ws_hidden_top = ws_hidden_set.clone();
                        return g
                            .on_drag(
                                DragRefSection {
                                    key: drag_key,
                                    label: drag_label,
                                },
                                |drag, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.new(|_| DragRefSectionPreview {
                                        label: drag.label.clone(),
                                    })
                                },
                            )
                            .drag_over::<DragRefSection>(|style, _, _, cx| {
                                style.border_t_2().border_color(cx.theme().primary)
                            })
                            .on_drop(move |drag: &DragRefSection, w, cx| {
                                let from = drag.key.clone();
                                let to = drop_key.clone();
                                let _ = owner_drop.update(cx, |v, cx| {
                                    v.reorder_ref_section(&from, &to, w, cx);
                                });
                            })
                            .context_menu(move |menu, _, _| {
                                let o_up = owner_sec.clone();
                                let o_down = owner_sec.clone();
                                let o_hide = owner_sec.clone();
                                let o_ws = owner_sec.clone();
                                let k_up = section_key.clone();
                                let k_down = section_key.clone();
                                let k_hide = section_key.clone();
                                let k_ws = section_key.clone();
                                let is_ref_prefix =
                                    section_key.starts_with("refs/") && section_key.ends_with('/');
                                menu.item(
                                    PopupMenuItem::new("上移分组")
                                        .icon(shell::menu_icon("arrow-up"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_up.update(cx, |v, cx| {
                                                v.move_ref_section(&k_up, -1, w, cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("下移分组")
                                        .icon(shell::menu_icon("arrow-down"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_down.update(cx, |v, cx| {
                                                v.move_ref_section(&k_down, 1, w, cx);
                                            });
                                        }),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new("隐藏此分组")
                                        .icon(shell::menu_icon("eye-off"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o_hide.update(cx, |v, cx| {
                                                if !v.ui_state.git_ref_hidden.contains(&k_hide) {
                                                    v.ui_state.git_ref_hidden.push(k_hide.clone());
                                                    v.persist_ui_state(cx);
                                                    v.rebuild_ref_tree(cx);
                                                }
                                            });
                                        }),
                                )
                                .when(is_ref_prefix, |m| {
                                    let already_hidden = ws_hidden_top.contains(&k_ws);
                                    m.item(
                                        PopupMenuItem::new(if already_hidden {
                                            "取消工作区隐藏此目录"
                                        } else {
                                            "在工作区全部仓库隐藏此目录"
                                        })
                                        .icon(shell::menu_icon(if already_hidden {
                                            "eye"
                                        } else {
                                            "eye-off"
                                        }))
                                        .on_click(
                                            move |_, w, cx| {
                                                let _ = o_ws.update(cx, |v, cx| {
                                                    v.toggle_workspace_hidden_ref_rule(
                                                        k_ws.clone(),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                })
                            })
                            .into_any_element();
                    }
                    if section_key.starts_with("refs/") && section_key.ends_with('/') {
                        let o_ws = owner_sec.clone();
                        let k_ws = section_key.clone();
                        let already_hidden = ws_hidden_set.contains(&k_ws);
                        return g
                            .context_menu(move |menu, _, _| {
                                let o = o_ws.clone();
                                let k = k_ws.clone();
                                menu.item(
                                    PopupMenuItem::new(if already_hidden {
                                        "取消工作区隐藏此目录"
                                    } else {
                                        "在工作区全部仓库隐藏此目录"
                                    })
                                    .icon(shell::menu_icon(if already_hidden {
                                        "eye"
                                    } else {
                                        "eye-off"
                                    }))
                                    .on_click(
                                        move |_, w, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.toggle_workspace_hidden_ref_rule(
                                                    k.clone(),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                )
                            })
                            .into_any_element();
                    }
                    return g.into_any_element();
                }
                if let Some(wt) = r.worktree.clone() {
                    let wt_path = wt.path.clone();
                    let is_cur_wt = cur_wt_abs.as_ref().is_some_and(|abs| abs == &wt_path);
                    let is_primary_wt = primary_wt_abs.as_ref().is_some_and(|abs| abs == &wt_path);
                    let can_open = !wt.prunable;
                    let has_wt_tip = wt.tip_oid.is_some();
                    let wt_focused = r.focused;
                    let wt_anchor = wt
                        .ref_name
                        .clone()
                        .zip(wt.tip_oid.clone())
                        .map(|(name, oid)| Anchor { name, oid });
                    let open_click = wt_path.clone();
                    let open_btn = wt_path.clone();
                    let open_menu = wt_path.clone();
                    let copy_path = wt_path.display().to_string();
                    let o_btn = owner_list.clone();
                    let o_click = owner_list.clone();
                    let o_menu = owner_list.clone();
                    let status_badge = if wt.prunable {
                        Some(("待核实", shell::Tone::Danger))
                    } else if wt.locked {
                        Some(("锁定", shell::Tone::Warning))
                    } else if is_cur_wt {
                        Some(("当前", shell::Tone::Success))
                    } else if is_primary_wt {
                        Some(("主检出", shell::Tone::Warning))
                    } else {
                        None
                    };
                    let tip_suffix = if can_open && has_wt_tip {
                        "\n单击定位最新提交 · 双击打开此工作树"
                    } else if can_open {
                        "\n双击打开此工作树（当前尚无提交）"
                    } else if has_wt_tip {
                        "\n单击定位最新提交 · 目录待核实"
                    } else {
                        "\n目录不可访问或待核实"
                    };
                    let content = if wt.is_template {
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .items_center()
                            .child(shell::badge("模板", shell::Tone::Primary, cx))
                            .child(div().flex_1().min_w_0().truncate().child(wt.branch.clone()))
                            .into_any_element()
                    } else if let Some((ref req_id, ref req_title)) = wt.req {
                        let main_line = if req_title.trim().is_empty() {
                            wt.branch.clone()
                        } else {
                            req_title.clone()
                        };
                        let show_branch_sub =
                            !req_title.trim().is_empty() && !wt.branch.contains(req_id.as_str());
                        let title_el = div()
                            .w_full()
                            .min_w_0()
                            .text_size(crate::themes::type_scale(cx).compact)
                            .text_color(cx.theme().foreground)
                            .child(main_line);
                        let title_el = if wrap_wt {
                            title_el.whitespace_normal().line_height(px(16.))
                        } else {
                            title_el.truncate()
                        };
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_1()
                                    .items_center()
                                    .child(shell::badge(req_id.clone(), shell::Tone::Success, cx))
                                    .when_some(status_badge, |e, (lbl, tone)| {
                                        e.child(shell::badge(lbl, tone, cx))
                                    }),
                            )
                            .child(title_el)
                            .when(show_branch_sub, |col| {
                                col.child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1()
                                        .items_center()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            shell::icon("git-branch")
                                                .size(px(10.5))
                                                .flex_shrink_0(),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(wt.branch.clone()),
                                        ),
                                )
                            })
                            .into_any_element()
                    } else {
                        let branch_el = div()
                            .flex_1()
                            .min_w_0()
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(cx.theme().muted_foreground)
                            .child(wt.branch.clone());
                        let branch_el = if wrap_wt {
                            branch_el.whitespace_normal().line_height(px(15.))
                        } else {
                            branch_el.truncate()
                        };
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .child(wt.dir_name.clone()),
                                    )
                                    .when_some(status_badge, |e, (lbl, tone)| {
                                        e.child(shell::badge(lbl, tone, cx))
                                    }),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_1()
                                    .items_start()
                                    .child(
                                        shell::icon("git-branch")
                                            .size(px(11.))
                                            .mt(px(2.))
                                            .flex_shrink_0()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(branch_el),
                            )
                            .into_any_element()
                    };
                    let refs_focus_wt = refs_focus_cb.clone();
                    return row
                        .when(wt_focused || is_cur_wt, |e| e.bg(refs_sel_bg))
                        .when(!wt_focused && !is_cur_wt, |e| {
                            e.hover(|s| s.bg(cx.theme().list_hover))
                        })
                        .when(!busy && (can_open || has_wt_tip), |e| {
                            e.cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                    w.focus(&refs_focus_wt, cx);
                                })
                        })
                        .child(
                            shell::icon(r.icon)
                                .size(px(15.))
                                .flex_shrink_0()
                                .when(!wt.is_template, |e| e.mt(px(2.)))
                                .text_color(if wt.prunable {
                                    cx.theme().danger
                                } else if wt.is_template {
                                    cx.theme().primary
                                } else {
                                    cx.theme().link
                                }),
                        )
                        .child(content)
                        .child(
                            Button::new(("open-wt", i))
                                .xsmall()
                                .ghost()
                                .disabled(!can_open)
                                .icon(shell::icon("folder-open").size(px(13.)))
                                .tooltip(if can_open {
                                    "打开工作树"
                                } else {
                                    "目录已失效或待核实"
                                })
                                .on_click(move |_, w, cx| {
                                    cx.stop_propagation();
                                    let _ = o_btn.update(cx, |v, cx| {
                                        v.open_worktree(open_btn.clone(), w, cx);
                                    });
                                }),
                        )
                        .tooltip(move |w, cx| {
                            Tooltip::new(format!("{hint}{tip_suffix}")).build(w, cx)
                        })
                        .when(!busy && (can_open || has_wt_tip), |e| {
                            e.on_click(move |event: &ClickEvent, w, cx| {
                                if event.click_count() >= 2 && can_open {
                                    let _ = o_click.update(cx, |v, cx| {
                                        v.open_worktree(open_click.clone(), w, cx);
                                    });
                                } else {
                                    let _ = o_click.update(cx, |v, cx| {
                                        v.locate_worktree_commit(i, w, cx);
                                    });
                                }
                            })
                        })
                        .context_menu(move |menu, _, _| {
                            let o = o_menu.clone();
                            let o_loc = o_menu.clone();
                            let o_iso = o_menu.clone();
                            let p_open = open_menu.clone();
                            let p_copy = copy_path.clone();
                            let iso_anchor = wt_anchor.clone();
                            menu.item(
                                PopupMenuItem::new("定位最新提交")
                                    .disabled(!has_wt_tip || busy)
                                    .icon(shell::menu_icon("locate-fixed"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_loc.update(cx, |v, cx| {
                                            v.locate_worktree_commit(i, w, cx);
                                        });
                                    }),
                            )
                            .when_some(iso_anchor, |m, anchor| {
                                m.item(
                                    PopupMenuItem::new("仅查看此分支历史")
                                        .disabled(busy)
                                        .icon(shell::menu_icon("filter"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_iso.update(cx, |v, cx| {
                                                v.isolate_ref_anchor(anchor.clone(), w, cx);
                                            });
                                        }),
                                )
                            })
                            .item(
                                PopupMenuItem::new("打开工作树")
                                    .disabled(!can_open)
                                    .icon(shell::menu_icon("folder-open"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.open_worktree(p_open.clone(), w, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("在运维中执行命令 / 启动服务")
                                    .icon(shell::menu_icon("play"))
                                    .on_click({
                                        let o = o_menu.clone();
                                        let dir = wt_path.clone();
                                        move |_, w, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                let rel = v
                                                    .git
                                                    .as_ref()
                                                    .map(|p| {
                                                        v.primary_repo_rel(&p.snapshot.checkout)
                                                    })
                                                    .unwrap_or_else(|| v.repo_rel_for_dir(&dir));
                                                v.open_ops_for_checkout(rel, dir.clone(), w, cx);
                                            });
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("用默认编辑器打开")
                                    .icon(shell::menu_icon("code"))
                                    .on_click({
                                        let o = o_menu.clone();
                                        let dir = wt_path.clone();
                                        move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                let rel = v
                                                    .git
                                                    .as_ref()
                                                    .map(|p| {
                                                        v.primary_repo_rel(&p.snapshot.checkout)
                                                    })
                                                    .unwrap_or_else(|| v.repo_rel_for_dir(&dir));
                                                v.open_path_in_external(
                                                    dir.clone(),
                                                    &rel,
                                                    None,
                                                    None,
                                                    false,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("在默认终端打开")
                                    .icon(shell::menu_icon("square-terminal"))
                                    .on_click({
                                        let o = o_menu.clone();
                                        let dir = wt_path.clone();
                                        move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                let rel = v
                                                    .git
                                                    .as_ref()
                                                    .map(|p| {
                                                        v.primary_repo_rel(&p.snapshot.checkout)
                                                    })
                                                    .unwrap_or_else(|| v.repo_rel_for_dir(&dir));
                                                v.open_path_in_external(
                                                    dir.clone(),
                                                    &rel,
                                                    None,
                                                    None,
                                                    true,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("复制路径")
                                    .icon(shell::menu_icon("copy"))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            p_copy.clone(),
                                        ));
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("移除工作树…")
                                    .icon(shell::menu_icon("folder-minus"))
                                    .on_click({
                                        let o = o_menu.clone();
                                        let rm = wt_path.display().to_string();
                                        move |_, w, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.choose_action(
                                                    GitAction::WorktreeRemove,
                                                    None,
                                                    Some(&rm),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                        })
                        .into_any_element();
                }
                let shown = r.shown;
                let selected = r.selected;
                let has_target = r.target.is_some();
                let o_sel = owner_list.clone();
                let row_tip = if has_target {
                    format!("{hint}\n单击定位最新提交")
                } else {
                    hint
                };
                let refs_focus_ref = refs_focus_cb.clone();
                let row = row
                    .when(selected, |e| e.bg(refs_sel_bg))
                    .when(!selected && !busy, |e| {
                        e.hover(|s| s.bg(cx.theme().list_hover))
                    })
                    .when(!busy && has_target, |e| {
                        e.cursor_pointer().on_click(move |_, w, cx| {
                            w.focus(&refs_focus_ref, cx);
                            let _ = o_sel.update(cx, |v, cx| {
                                v.locate_tree_ref_commit(i, w, cx);
                            });
                        })
                    })
                    .child(shell::icon(r.icon).size(px(15.)).text_color(if r.current {
                        cx.theme().success
                    } else {
                        cx.theme().muted_foreground
                    }))
                    .child(
                        div()
                            .id(("ref-name", i))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(r.label.clone())
                            .when(r.current, |e| e.font_weight(FontWeight::SEMIBOLD))
                            .tooltip(move |w, cx| Tooltip::new(row_tip.clone()).build(w, cx)),
                    );
                let Some(a) = &r.target else {
                    return row.into_any_element();
                };
                let o_eye = owner_list.clone();
                let ab_text = if r.upstream_gone {
                    None
                } else {
                    r.ahead_behind.and_then(|(a, b)| match (a, b) {
                        (0, 0) => None,
                        (a, 0) => Some(format!("↑{a}")),
                        (0, b) => Some(format!("↓{b}")),
                        (a, b) => Some(format!("↑{a}↓{b}")),
                    })
                };
                let row = row
                    .when(r.upstream_gone, |e| {
                        e.child(shell::badge("上游已删", shell::Tone::Warning, cx))
                    })
                    .when_some(ab_text, |e, txt| {
                        e.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.))
                                .text_color(cx.theme().muted_foreground)
                                .child(txt),
                        )
                    })
                    .when(r.current, |e| {
                        e.child(shell::badge("当前", shell::Tone::Success, cx))
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .opacity(if shown && all { 0.24 } else { 1.0 })
                            .hover(|s| s.opacity(1.0))
                            .child(
                                Button::new(("show-ref", i))
                                    .xsmall()
                                    .ghost()
                                    .disabled(busy)
                                    .icon(
                                        shell::icon(if shown { "eye" } else { "eye-off" })
                                            .size(px(14.))
                                            .when(!shown, |ic| ic.text_color(cx.theme().warning)),
                                    )
                                    .tooltip(if shown {
                                        "从历史起点移除 · 最后一项恢复全部"
                                    } else {
                                        "加入当前历史范围"
                                    })
                                    .on_click(move |_, w, cx| {
                                        cx.stop_propagation();
                                        let _ = o_eye.update(cx, |v, cx| {
                                            v.select_ref(i, true, w, cx);
                                        });
                                    }),
                            ),
                    );
                let anchor = a.clone();
                let owner_ctx = owner_list.clone();
                let ws_hidden_row = ws_hidden_set.clone();
                row.context_menu(move |menu, _, cx| {
                    let o_loc = owner_ctx.clone();
                    let o_iso = owner_ctx.clone();
                    let iso_anchor = anchor.clone();
                    let m = menu
                        .when(anchor.name.starts_with("stash@{"), |m| {
                            let o_st = owner_ctx.clone();
                            let sel = anchor.name.clone();
                            m.item(
                                PopupMenuItem::new("查看储藏文件…")
                                    .disabled(busy)
                                    .icon(shell::menu_icon("eye"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_st.update(cx, |v, cx| {
                                            v.open_stash_preview(sel.clone(), w, cx);
                                        });
                                    }),
                            )
                        })
                        .item(
                            PopupMenuItem::new("定位最新提交")
                                .disabled(busy)
                                .icon(shell::menu_icon("locate-fixed"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_loc.update(cx, |v, cx| {
                                        v.locate_tree_ref_commit(i, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("仅查看此分支历史")
                                .disabled(busy)
                                .icon(shell::menu_icon("filter"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_iso.update(cx, |v, cx| {
                                        v.isolate_ref_anchor(iso_anchor.clone(), w, cx);
                                    });
                                }),
                        )
                        .separator();
                    let mut m = super::commands::object_menu(
                        m,
                        owner_ctx.clone(),
                        ticket,
                        anchor.oid.clone(),
                        Some(anchor.name.clone()),
                        cx,
                    );
                    if anchor.name.starts_with("refs/") {
                        let o_ws = owner_ctx.clone();
                        let name_ws = anchor.name.clone();
                        let already_hidden = ws_hidden_row.contains(&name_ws);
                        m = m.separator().item(
                            PopupMenuItem::new(if already_hidden {
                                "取消工作区隐藏此分支"
                            } else {
                                "在工作区全部仓库隐藏此分支"
                            })
                            .icon(shell::menu_icon(if already_hidden {
                                "eye"
                            } else {
                                "eye-off"
                            }))
                            .on_click(move |_, w, cx| {
                                let _ = o_ws.update(cx, |v, cx| {
                                    v.toggle_workspace_hidden_ref_rule(name_ws.clone(), w, cx);
                                });
                            }),
                        );
                    }
                    m
                })
                .into_any_element()
            })
            .min_h_0()
            .flex_1()
            .mx_1(),
        )
    }
}
