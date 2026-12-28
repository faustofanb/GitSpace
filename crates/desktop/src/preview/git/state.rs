//! Git 页子面板状态（变更、文件、检索、批注、弹窗）与 `GitPage` 主结构。

use super::*;

/// 「工作区变更」模式的筛选、折叠、多选与虚拟化列表缓存状态。
#[derive(Clone, Copy, Default)]
pub(in crate::preview) struct ReviewOptions {
    pub(in crate::preview) category: gitspace_domain::history::ReviewFilter,
    pub(in crate::preview) composer_collapsed: bool,
}

/// 当前检出独立的变更列表与审阅选项。
pub(in crate::preview) struct ChangesPaneState {
    pub(in crate::preview) options: ReviewOptions,
    pub(in crate::preview) filter: Entity<InputState>,
    pub(in crate::preview) _filter_sub: Subscription,
    pub(in crate::preview) folded_dirs: BTreeSet<String>,
    pub(in crate::preview) folded_version: u64,
    pub(in crate::preview) selected: BTreeSet<usize>,
    pub(in crate::preview) anchor: Option<usize>,
    pub(in crate::preview) staged_folded: bool,
    pub(in crate::preview) unstaged_folded: bool,
    pub(in crate::preview) generated_folded: bool,
    pub(in crate::preview) scroll: UniformListScrollHandle,
    pub(in crate::preview) rows_cache: RefCell<Option<ChangesRowsCache>>,
}

/// 批量操作只接收匹配当前筛选的路径，已暂存与工作区两侧严格隔离。
pub(in crate::preview) fn filtered_index_paths(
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
pub(in crate::preview) fn next_review_row(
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
    pub(in crate::preview) fn new(filter: Entity<InputState>, sub: Subscription) -> Self {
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
    pub(in crate::preview) fn bump_cache(&mut self) {
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 切换单个目录的折叠状态并推进缓存版本。
    pub(in crate::preview) fn toggle_dir(&mut self, store_key: String) {
        if !self.folded_dirs.remove(&store_key) {
            self.folded_dirs.insert(store_key);
        }
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 批量替换折叠目录集合并推进缓存版本。
    pub(in crate::preview) fn set_folded_dirs(&mut self, dirs: BTreeSet<String>) {
        self.folded_dirs = dirs;
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 返回已缓存或按需重建的虚拟化变更显示模型（单次 O(N) 树聚合，将生成文件折入独立组）。
    pub(in crate::preview) fn display_model(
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
    pub(in crate::preview) fn reset_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }
}

/// 「仓库文件」浏览与预览模式的完整子状态。
pub(in crate::preview) struct RepoFilesState {
    pub(in crate::preview) all: Arc<Vec<PathBuf>>,
    pub(in crate::preview) filtered: Vec<PathBuf>,
    pub(in crate::preview) filtered_version: u64,
    pub(in crate::preview) search: Entity<InputState>,
    pub(in crate::preview) _search_sub: Subscription,
    pub(in crate::preview) folded: BTreeSet<String>,
    pub(in crate::preview) folded_version: u64,
    pub(in crate::preview) entries_cache: RefCell<Option<RepoFilesEntriesCache>>,
    pub(in crate::preview) list_scroll: UniformListScrollHandle,
    pub(in crate::preview) selected: Option<PathBuf>,
    pub(in crate::preview) preview: Option<gitspace_workspace::RepoFilePreview>,
    pub(in crate::preview) preview_lines: Arc<Vec<String>>,
    pub(in crate::preview) preview_syntax: Option<(syntax::Lang, u8, Arc<Vec<syntax::LineTokens>>)>,
    pub(in crate::preview) preview_image: Option<PathBuf>,
    pub(in crate::preview) preview_svg_source: bool,
    pub(in crate::preview) preview_scroll: UniformListScrollHandle,
    pub(in crate::preview) selection: diff_selection::PlainSelectionState,
    pub(in crate::preview) loaded_oid: Option<Oid>,
    pub(in crate::preview) loaded: bool,
    pub(in crate::preview) origins: Arc<Vec<LineOrigin>>,
    pub(in crate::preview) annotate: bool,
}

impl RepoFilesState {
    /// 构建仓库文件浏览子状态并持有检索框订阅。
    pub(in crate::preview) fn new(search: Entity<InputState>, sub: Subscription) -> Self {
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
            preview_image: None,
            preview_svg_source: false,
            preview_scroll: UniformListScrollHandle::new(),
            selection: diff_selection::PlainSelectionState::default(),
            loaded_oid: None,
            loaded: false,
            origins: Arc::new(vec![]),
            annotate: false,
        }
    }

    /// 根据检索词过滤仓库全部文件列表并推进缓存版本。
    pub(in crate::preview) fn filter(&mut self, cx: &App) {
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
    pub(in crate::preview) fn toggle_dir(&mut self, key: String) {
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        self.folded_version = self.folded_version.wrapping_add(1);
    }

    /// 移除目录折叠键并推进缓存版本。
    pub(in crate::preview) fn unfold_dir(&mut self, key: &str) {
        if self.folded.remove(key) {
            self.folded_version = self.folded_version.wrapping_add(1);
        }
    }

    /// 写入预览结果并一次性切分缓存文本行，避免每帧重复切行分配。
    pub(in crate::preview) fn set_preview(
        &mut self,
        preview: Option<gitspace_workspace::RepoFilePreview>,
    ) {
        self.preview_lines = Arc::new(
            preview
                .as_ref()
                .and_then(|p| p.text.as_deref())
                .map(|t| t.lines().map(str::to_owned).collect())
                .unwrap_or_default(),
        );
        self.preview_syntax = None;
        self.preview_image = None;
        self.preview_svg_source = false;
        self.preview = preview;
    }

    /// 返回已缓存的目录树/平铺行清单（零 `Vec<Change>` 临时分配）。
    pub(in crate::preview) fn entries(
        &self,
        file_tree_mode: bool,
        cx: &App,
    ) -> Arc<Vec<FileEntry>> {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.entries_with_search(file_tree_mode, searching)
    }

    /// 按显式检索标志返回缓存行清单（供 `scroll_to_file` 复用）。
    pub(in crate::preview) fn entries_with_search(
        &self,
        file_tree_mode: bool,
        searching: bool,
    ) -> Arc<Vec<FileEntry>> {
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
    pub(in crate::preview) fn scroll_to_file(&self, target: &Path, file_tree_mode: bool) {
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
pub(in crate::preview) struct DiffFindState {
    pub(in crate::preview) open: bool,
    pub(in crate::preview) input: Entity<InputState>,
    pub(in crate::preview) _sub: Subscription,
    pub(in crate::preview) matches: Vec<(usize, std::ops::Range<usize>)>,
    pub(in crate::preview) cursor: usize,
}

impl DiffFindState {
    /// 构建差异页内搜索状态并持有输入订阅。
    pub(in crate::preview) fn new(input: Entity<InputState>, sub: Subscription) -> Self {
        Self {
            open: false,
            input,
            _sub: sub,
            matches: vec![],
            cursor: 0,
        }
    }

    /// 按当前差异搜索框重新扫描命中区间（大小写不敏感，上限 10,000 条）。
    pub(in crate::preview) fn recompute(&mut self, patch: &Patch, cx: &App) {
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
    pub(in crate::preview) fn close(&mut self) {
        self.open = false;
        self.matches.clear();
        self.cursor = 0;
    }
}

/// 行级审阅批注侧栏状态。
pub(in crate::preview) struct AnnotationPaneState {
    pub(in crate::preview) items: Vec<gitspace_workspace::GitLineAnnotation>,
    /// 最近成功读取或保存的版本，避免另一窗口更新后被当前缓存覆盖。
    pub(in crate::preview) saved: Vec<gitspace_workspace::GitLineAnnotation>,
    pub(in crate::preview) open: bool,
    pub(in crate::preview) scope_all: bool,
    /// 原始路径、批注正文、选段共用同一查询，状态在当前检出内隔离。
    pub(in crate::preview) filter: Entity<InputState>,
    pub(in crate::preview) _filter_subscription: Subscription,
    pub(in crate::preview) status: usize,
    pub(in crate::preview) browse_paths: bool,
    pub(in crate::preview) preview_jump: Option<(PathBuf, usize)>,
    /// 待跨文件/展开折叠完成的定位目标 `(file_path, left, line_no)`。
    pub(in crate::preview) pending_jump: Option<(String, bool, usize)>,
    /// 若当前检出为受管需求任务树，记录对应需求编号以启用 `review-notes.md` 同步提示。
    pub(in crate::preview) managed_req_id: Option<String>,
    /// 当前受管需求任务树官方 `review-notes.md` 批注只读镜像。
    pub(in crate::preview) req_review_notes: Vec<gitspace_application::review::Note>,
}

impl AnnotationPaneState {
    /// 构建批注侧栏状态。
    pub(in crate::preview) fn new(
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
pub(in crate::preview) struct ActionModalState {
    pub(in crate::preview) open: bool,
    pub(in crate::preview) target: Option<Oid>,
    /// 保留提交/修补时的完整多行说明（单行 `InputState` 会剥离换行符）。
    pub(in crate::preview) multiline: Option<String>,
    pub(in crate::preview) kind: GitAction,
    pub(in crate::preview) parameter: Entity<InputState>,
    /// 推送附加选项（`-u` / `--force-with-lease`）。
    pub(in crate::preview) push_options: gitspace_domain::history::PushOptions,
    /// 储藏附加选项（`-m` / `-u` / `--keep-index`）。
    pub(in crate::preview) stash_options: gitspace_domain::history::StashOptions,
    /// 可视化交互式变基绑定的逐笔自定义提交说明覆盖表。
    pub(in crate::preview) rebase_messages: BTreeMap<Oid, String>,
}

impl ActionModalState {
    /// 构建默认关闭的写操作参数抽屉状态。
    pub(in crate::preview) fn new(kind: GitAction, parameter: Entity<InputState>) -> Self {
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
    pub(in crate::preview) fn close(&mut self) {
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
pub(in crate::preview) struct GitPageInit {
    pub(in crate::preview) query: Query,
    pub(in crate::preview) tabs: Vec<CheckoutIdentity>,
    pub(in crate::preview) inactive: Vec<SavedTab>,
    pub(in crate::preview) collapsed_tab_groups: BTreeSet<String>,
    pub(in crate::preview) snapshot: Arc<History>,
    pub(in crate::preview) status: gitspace_domain::history::Status,
    pub(in crate::preview) tree: Vec<TreeRow>,
    pub(in crate::preview) action_records: Vec<gitspace_workspace::ActionRecord>,
    pub(in crate::preview) nav: Navigator,
    pub(in crate::preview) layout: Layout,
    pub(in crate::preview) badges: BTreeMap<Oid, Vec<RefBadge>>,
    pub(in crate::preview) authors: Arc<Vec<(String, usize)>>,
    pub(in crate::preview) max_lane: usize,
    pub(in crate::preview) author: Option<String>,
    pub(in crate::preview) compare_base: Option<Oid>,
    pub(in crate::preview) file_tree_mode: bool,
    pub(in crate::preview) graph: Vec<GraphLane>,
    pub(in crate::preview) graph_state: GraphState,
    pub(in crate::preview) mode: GitMode,
    pub(in crate::preview) search: Entity<InputState>,
    pub(in crate::preview) detail: Details,
    pub(in crate::preview) scroll: UniformListScrollHandle,
    pub(in crate::preview) files_scroll: UniformListScrollHandle,
    pub(in crate::preview) patch_scroll: UniformListScrollHandle,
    pub(in crate::preview) focused_ref_key: Option<String>,
    pub(in crate::preview) commit_msg: Entity<TextareaState>,
    pub(in crate::preview) commit_amend: bool,
    pub(in crate::preview) changes_filter: Entity<InputState>,
    pub(in crate::preview) changes_folded_dirs: BTreeSet<String>,
    pub(in crate::preview) review_options: ReviewOptions,
    pub(in crate::preview) staged_folded: bool,
    pub(in crate::preview) unstaged_folded: bool,
    pub(in crate::preview) generated_folded: bool,
    pub(in crate::preview) changes_scroll: UniformListScrollHandle,
    pub(in crate::preview) repo_files_search: Option<Entity<InputState>>,
    pub(in crate::preview) repo_files_folded: BTreeSet<String>,
    pub(in crate::preview) repo_files_selected: Option<PathBuf>,
    pub(in crate::preview) repo_files_list_scroll: UniformListScrollHandle,
    pub(in crate::preview) repo_files_preview_scroll: UniformListScrollHandle,
    pub(in crate::preview) repo_files_all: Arc<Vec<PathBuf>>,
    pub(in crate::preview) repo_files_loaded_oid: Option<Oid>,
    pub(in crate::preview) repo_files_loaded: bool,
    pub(in crate::preview) repo_files_preview: Option<gitspace_workspace::RepoFilePreview>,
    pub(in crate::preview) repo_files_preview_lines: Arc<Vec<String>>,
    pub(in crate::preview) file_history: Option<FileHistoryState>,
    pub(in crate::preview) diff_find_input: Option<Entity<InputState>>,
    pub(in crate::preview) diff_find_open: bool,
    pub(in crate::preview) term: TermDrawerState,
    pub(in crate::preview) selected_req_id: Option<String>,
    pub(in crate::preview) annotations: AnnotationPaneState,
    pub(in crate::preview) checkpoints_open: bool,
    pub(in crate::preview) checkpoints_entries: Vec<gitspace_domain::checkpoints::CheckpointEntry>,
    pub(in crate::preview) checkpoints_active_diff: Option<checkpoints::ActiveCheckpointDiff>,
    pub(in crate::preview) checkpoints_compare_from: Option<gitspace_application::review::Uuid>,
    pub(in crate::preview) quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
}

/// 前台视图。筛选不修改图的拓扑关系。
pub(in crate::preview) struct GitPage {
    pub(in crate::preview) query: Query,
    pub(in crate::preview) tabs: Vec<CheckoutIdentity>,
    pub(in crate::preview) inactive: Vec<SavedTab>,
    /// 当前被折叠的同需求页签组集合（以需求编号为键）。
    pub(in crate::preview) collapsed_tab_groups: BTreeSet<String>,
    pub(in crate::preview) snapshot: Arc<History>,
    /// 与不可变历史快照解耦的可变工作区/暂存区状态，避免 `StatusRefreshed` 触发 `Arc::make_mut` 深拷贝万条提交。
    pub(in crate::preview) status: gitspace_domain::history::Status,
    pub(in crate::preview) tree: Vec<TreeRow>,
    pub(in crate::preview) tree_version: u64,
    pub(in crate::preview) action_records: Vec<gitspace_workspace::ActionRecord>,
    pub(in crate::preview) nav: Navigator,
    pub(in crate::preview) layout: Layout,
    pub(in crate::preview) badges: BTreeMap<Oid, Vec<RefBadge>>,
    pub(in crate::preview) authors: Arc<Vec<(String, usize)>>,
    pub(in crate::preview) max_lane: usize,
    pub(in crate::preview) found: Option<BTreeSet<Oid>>,
    pub(in crate::preview) author: Option<String>,
    pub(in crate::preview) compare_base: Option<Oid>,
    pub(in crate::preview) file_tree_mode: bool,
    pub(in crate::preview) folded_dirs: BTreeSet<String>,
    pub(in crate::preview) page_error: Option<String>,
    /// 详情顶部提交消息区是否展开显示全部正文。
    pub(in crate::preview) commit_msg_expanded: bool,
    /// 当前在左侧引用/工作树栏中定位高亮的行键。
    pub(in crate::preview) focused_ref_key: Option<String>,
    pub(in crate::preview) graph: Vec<GraphLane>,
    pub(in crate::preview) graph_state: GraphState,
    pub(in crate::preview) filtered_graph: Arc<Vec<FilteredLane>>,
    pub(in crate::preview) full_search: Option<FullSearchState>,
    pub(in crate::preview) mode: GitMode,
    pub(in crate::preview) search: Entity<InputState>,
    pub(in crate::preview) _events: Subscription,
    pub(in crate::preview) visible: Vec<usize>,
    pub(in crate::preview) detail: Details,
    pub(in crate::preview) scroll: UniformListScrollHandle,
    pub(in crate::preview) files_scroll: UniformListScrollHandle,
    pub(in crate::preview) patch_scroll: UniformListScrollHandle,
    pub(in crate::preview) commit_msg: Entity<TextareaState>,
    pub(in crate::preview) commit_amend: bool,
    pub(in crate::preview) file_history: Option<FileHistoryState>,
    pub(in crate::preview) quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
    pub(in crate::preview) selected_req_id: Option<String>,
    /// 写操作参数抽屉子状态。
    pub(in crate::preview) action_modal: ActionModalState,
    /// 「工作区变更」筛选、折叠与多选子状态。
    pub(in crate::preview) changes: ChangesPaneState,
    /// 「仓库文件」浏览与预览子状态。
    pub(in crate::preview) repo_files: RepoFilesState,
    /// 差异页内搜索子状态。
    pub(in crate::preview) diff_find: DiffFindState,
    /// 底部内嵌命令与终端抽屉子状态。
    pub(in crate::preview) term: TermDrawerState,
    /// 行级审阅批注侧栏子状态。
    pub(in crate::preview) annotations: AnnotationPaneState,
    /// AI 编码检查点面板与对比上下文。
    pub(in crate::preview) checkpoints: checkpoints::CheckpointDrawerState,
    /// 当前仓库生效的 `git.generated_files` 规则（用于变更分组折叠、警示降噪与防误暂存）。
    pub(in crate::preview) generated_files: Vec<String>,
}

impl GitPage {
    /// 清空全部后台非激活 Git 页签缓存快照（闲置标签回收时调用）。
    pub(in crate::preview) fn trim_inactive_tabs(&mut self) {
        for slot in &mut self.inactive {
            slot.cached = None;
        }
    }

    /// 判断当前是否处于「工作区变更」模式。
    pub(in crate::preview) fn is_changes_mode(&self) -> bool {
        self.mode == GitMode::Changes
    }

    /// 返回当前详情区正在展示的提交（优先快照提交，其次全仓检索或文件历史选中提交）。
    pub(in crate::preview) fn active_commit(&self) -> Option<&Commit> {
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
    pub(in crate::preview) fn location(&self) -> Location {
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
    pub(in crate::preview) fn save_ui_prefs(&self, state: &mut WorkspaceUiState) {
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
        state.git_ignore_ws = self.layout.ignore_ws;
        state.git_file_tree = self.file_tree_mode;
        state.git_detail_bottom = self.layout.bottom;
    }

    /// 按当前差异搜索框重新扫描命中区间（大小写不敏感，上限 10,000 条）。
    pub(in crate::preview) fn recompute_diff_find(&mut self, cx: &App) {
        self.diff_find.recompute(&self.detail.patch, cx);
    }

    /// 从提交引用集合构建分类排序后的结构化提交徽标映射（当前分支 > 工作树 > 本地 > 标签 > 远端）。
    pub(in crate::preview) fn build_badges(
        snapshot: &History,
        anchors: &[Anchor],
    ) -> BTreeMap<Oid, Vec<RefBadge>> {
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
    pub(in crate::preview) fn save_tab(self) -> SavedTab {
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

    /// 返回携带当前最新可变工作区 `status` 的只读历史快照，避免快速暂存后预检读取陈旧 `snapshot.status`。
    pub(in crate::preview) fn snapshot_with_status(&self) -> Arc<History> {
        if self.snapshot.status == self.status {
            self.snapshot.clone()
        } else {
            let mut h = (*self.snapshot).clone();
            h.status = self.status.clone();
            Arc::new(h)
        }
    }

    /// 受管树的写入只在原需求中批准。
    pub(in crate::preview) fn primary(&self) -> bool {
        self.snapshot.checkout.git_dir == self.snapshot.checkout.repo.common.path
    }

    /// 全局停靠命令取消临时放大，让中栏重新可用。
    pub(in crate::preview) fn restore_columns(&mut self) {
        self.layout.focus_diff = false;
    }

    /// 明示检出身份、分支和 HEAD（根仓 `.` 映射为工作区目录名）。
    pub(in crate::preview) fn title_with_root(&self, workspace_root: Option<&Path>) -> String {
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
    pub(in crate::preview) fn status(&self) -> String {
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
    pub(in crate::preview) fn search_request(&self, cx: &App) -> Option<(HistorySearch, String)> {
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
    pub(in crate::preview) fn full_search_request(
        &self,
        cx: &App,
    ) -> Option<(FullHistorySearch, String)> {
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
    pub(in crate::preview) fn filter(&mut self, cx: &App) {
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
    pub(in crate::preview) fn in_history(&self) -> bool {
        self.mode == GitMode::History
    }

    /// 提交搜索或仓库文件过滤框聚焦。
    pub(in crate::preview) fn focus_search(&self, window: &mut Window, cx: &mut App) {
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
    pub(in crate::preview) fn input(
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
pub(in crate::preview) struct LocateHint {
    /// 左侧引用栏应高亮的行键（如 `trees/0` 或 `refs/heads/main`）。
    pub(in crate::preview) ref_key: Option<String>,
    /// 加载完成后强制将目标提交滚动至列表中部（必要时清空不匹配的提交筛选）。
    pub(in crate::preview) center_commit: bool,
    /// 定位结果的可选状态栏回执。
    pub(in crate::preview) receipt: Option<String>,
}

/// 只接受窗口原请求的结果，不在 GUI 线程执行 Git。
pub(in crate::preview) enum Response {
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
        preview_image: Option<PathBuf>,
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
    /// 预检发现仓库状态或引用确实发生外部变更时触发静默刷新并提示用户核对。
    SnapshotStaleRefresh {
        checkout: CheckoutIdentity,
        message: String,
    },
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
    pub(in crate::preview) fn outcome(self) -> Outcome {
        Outcome::Git(Box::new(self))
    }
}

/// 判断检出位置是否匹配外部刷新信号传入的仓库相对路径、目录短名或完整路径提示。
pub(in crate::preview) fn checkout_matches_hint(co: &CheckoutIdentity, hint: &str) -> bool {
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
pub(in crate::preview) fn assemble_loaded_response(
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
