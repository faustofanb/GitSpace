//! 需求工作台 `Board` 状态结构、筛选统计与快照装配。

use super::*;

/// 内嵌需求工作台状态。仅对所属工作区和本次快照有效。
pub(in crate::preview) struct Board {
    pub(in crate::preview) data: Snapshot,
    pub(in crate::preview) search: Entity<InputState>,
    pub(in crate::preview) _changes: Subscription,
    pub(in crate::preview) scroll: UniformListScrollHandle,
    pub(in crate::preview) panes: Entity<ResizableState>,
    pub(in crate::preview) list_focus: FocusHandle,
    pub(in crate::preview) _sizing: Subscription,
    /// 「2 变更审阅」三栏可拖拽宽度状态（跨文件切换保持不变）。
    pub(in crate::preview) review_panes: Entity<ResizableState>,
    /// 监听审阅三栏尺寸变更并触发重绘。
    pub(in crate::preview) _review_sizing: Subscription,
    /// 「2 变更审阅」右侧批注栏是否展开。
    pub(in crate::preview) review_notes_open: bool,
    pub(in crate::preview) query: WorkQuery,
    pub(in crate::preview) view_mode: WorkViewMode,
    pub(in crate::preview) active_tab: WorkTab,
    pub(in crate::preview) spec_doc_tab: SpecDocTab,
    pub(in crate::preview) sidebar_collapsed: bool,
    pub(in crate::preview) available_tags: Vec<(String, usize)>,
    pub(in crate::preview) available_repos: Vec<String>,
    pub(in crate::preview) available_years: Vec<String>,
    pub(in crate::preview) entries: Vec<Entry>,
    pub(in crate::preview) folded_dirs: BTreeSet<String>,
    pub(in crate::preview) tree_rows: Vec<WorkTreeRow>,
    pub(in crate::preview) batch_mode: bool,
    pub(in crate::preview) selected_ids: BTreeSet<String>,
    pub(in crate::preview) last_selected_id: Option<String>,
    pub(in crate::preview) current: Option<Focus>,
    pub(in crate::preview) selected_worktree: Option<String>,
    pub(in crate::preview) form: Option<Form>,
    pub(in crate::preview) inline_editor: Option<InlineBodyEditor>,
    pub(in crate::preview) inline_saving: bool,
    pub(in crate::preview) show_workspace_meta: bool,
    pub(in crate::preview) show_dod_details: bool,
    pub(in crate::preview) show_spec_versions: bool,
    pub(in crate::preview) spec_diff_pair: Option<(u64, u64)>,
    pub(in crate::preview) show_handoff_l2: bool,
    pub(in crate::preview) spec_ver_editor: Option<SpecVersionInlineForm>,
    pub(in crate::preview) expanded_rounds: BTreeSet<u64>,
    pub(in crate::preview) review: Option<Review>,
    pub(in crate::preview) changes: Option<changes::Panel>,
    /// 当前需求打开证据/交付面板失败时的内联阻因（`(req_id, message)`），避免只进通知铃铛。
    pub(in crate::preview) delivery_error: Option<(String, String)>,
    /// 需求正文、交接摘要与原始需求的预编译 Markdown LRU 缓存（避免逐帧重新解析）。
    pub(in crate::preview) md_cache:
        std::cell::RefCell<super::documents::DocLru<Arc<super::documents::CompiledMarkdown>>>,
    /// 单槽活跃 Markdown 缓存（原文 > 512 KiB 时也复用，避免详情页每帧重编译）。
    pub(in crate::preview) active_md: ActiveMdCache,
    /// 当前选中需求已异步预热的图片展示路径映射（键为相对引用或 `assets/<name>`）。
    pub(in crate::preview) selected_images: BTreeMap<String, PathBuf>,
    /// 当前图片预热对应的需求标识与主文档版本。
    pub(in crate::preview) selected_images_key: Option<(String, String)>,
    pub(in crate::preview) repo: usize,
    pub(in crate::preview) pick_seq: u64,
    pub(in crate::preview) _pick_save: Option<Task<()>>,
}

impl Board {
    /// 只读访问当前需求库中已加载的文档页，供 Git 视图与命令中心关联。
    pub(in crate::preview) fn pages(&self) -> impl Iterator<Item = &Arc<Page>> {
        self.data.shelf.library.pages.values()
    }

    /// 只读访问当前需求库文档存储句柄，供变更页受控更新轻量需求状态。
    pub(in crate::preview) fn vault(&self) -> &LocalVault {
        &self.data.vault
    }

    /// 只读访问当前快照的文档库（用于链接解析与会话目录文档查询）。
    pub(in crate::preview) fn library(&self) -> &gitspace_application::documents::Library {
        &self.data.shelf.library
    }

    /// 只读访问本工作区检测到的全部本地开发模板工作树（`.templates`）。
    pub(in crate::preview) fn template_worktrees(&self) -> &[WorktreeLink] {
        &self.data.template_worktrees
    }

    /// 统计当前列表中正式需求文档数与仅存在于活跃工作树的待建档项数。
    pub(in crate::preview) fn entry_doc_and_wt_counts(&self) -> (usize, usize) {
        let mut docs = 0usize;
        let mut wt_only = 0usize;
        for e in &self.entries {
            match e.focus {
                ItemFocus::Worktree(_) => wt_only += 1,
                ItemFocus::Saved(_) => docs += 1,
            }
        }
        (docs, wt_only)
    }

    /// 返回当前筛选结果中正式已建档需求（`Focus::Page`）可见数，不含独立草稿。
    pub(in crate::preview) fn visible_req_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.focus, ItemFocus::Saved(Focus::Page(_, _))))
            .count()
    }

    /// 根据需求编号查询预计算的 `WorkBucket`（供命令中心等跨视图复用）。
    pub(in crate::preview) fn bucket_for_id(&self, id: &str) -> Option<WorkBucket> {
        self.entries.iter().find(|e| e.id == id).map(Entry::bucket)
    }

    /// 返回当前筛选结果下所有可批量修改状态的已建档需求 ID（按展示顺序）。
    pub(in crate::preview) fn selectable_entry_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| matches!(e.focus, ItemFocus::Saved(Focus::Page(_, _))))
            .map(|e| e.id.clone())
            .collect()
    }

    /// 返回指定分组目录键下所有可批量选择的需求 ID。
    pub(in crate::preview) fn group_selectable_ids(&self, dir_key: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut in_group = false;
        let mut group_depth = 0usize;
        for row in &self.tree_rows {
            match row {
                WorkTreeRow::Dir { key, depth, .. } => {
                    if in_group && *depth <= group_depth {
                        break;
                    }
                    if key == dir_key {
                        in_group = true;
                        group_depth = *depth;
                    }
                }
                WorkTreeRow::Item { entry_idx, .. } if in_group => {
                    if let Some(e) = self.entries.get(*entry_idx)
                        && matches!(e.focus, ItemFocus::Saved(Focus::Page(_, _)))
                    {
                        out.push(e.id.clone());
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// 批量设置已勾选轻量需求状态（跳过受管需求，仅执行一次刷新与汇总提示）。
    pub(in crate::preview) fn toggle_batch_selection(&mut self, id: &str, shift: bool) {
        let ordered = self.selectable_entry_ids();
        if shift
            && let Some(anchor) = self.last_selected_id.clone()
            && let (Some(a), Some(b)) = (
                ordered.iter().position(|x| x == &anchor),
                ordered.iter().position(|x| x == id),
            )
        {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            for item in &ordered[lo..=hi] {
                self.selected_ids.insert(item.clone());
            }
            self.last_selected_id = Some(id.to_owned());
            return;
        }
        if !self.selected_ids.remove(id) {
            self.selected_ids.insert(id.to_owned());
        }
        self.last_selected_id = Some(id.to_owned());
    }

    /// 构造当前需求详情页安全本地图片解析器（仅读内存缓存，绝不在 render 读盘）。
    pub(in crate::preview) fn image_resolver(&self) -> super::documents::ImageResolver {
        let cache = self.selected_images.clone();
        Rc::new(move |raw_rel: &str| cache.get(raw_rel).cloned())
    }

    /// 判断当前选中需求是否尚待异步预热 Markdown 内嵌图片与 `assets/` 缩略图。
    pub(in crate::preview) fn needs_work_images(&self) -> bool {
        let Some(Focus::Page(id, _)) = &self.current else {
            return false;
        };
        let Some(page) = self.data.shelf.library.pages.get(id) else {
            return false;
        };
        let art_len = self.cached_artifacts(id).map_or(0, |a| a.assets.len());
        let has_handoff = self.cached_handoff(id).is_some();
        let has_orig = self.cached_original(id).is_some();
        let sig = format!("{}:{art_len}:{has_handoff}:{has_orig}", page.version.0);
        self.selected_images_key
            .as_ref()
            .is_none_or(|(rid, s)| rid != id || s != &sig)
    }

    /// 只读访问当前需求库中已出现的业务标签及频次统计（频次降序）。
    pub(in crate::preview) fn available_tags(&self) -> &[(String, usize)] {
        &self.available_tags
    }

    /// 读取或预编译需求详情页 Markdown 缓存（16 条 / 4 MiB；> 512 KiB 写入单槽活跃缓存）。
    pub(in crate::preview) fn compiled_markdown(
        &self,
        slot: &str,
        text: &str,
        dark: bool,
    ) -> Arc<super::documents::CompiledMarkdown> {
        use std::hash::{Hash, Hasher};
        // 对超长文本使用长度+首尾采样指纹避免每帧对全文做 Hasher 扫描。
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        if text.len() <= 32 * 1024 {
            text.hash(&mut hasher);
        } else {
            let head_end = (0..=4096.min(text.len()))
                .rev()
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(0);
            let tail_start = (text.len().saturating_sub(4096)..=text.len())
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(text.len());
            text.len().hash(&mut hasher);
            text[..head_end].hash(&mut hasher);
            text[tail_start..].hash(&mut hasher);
        }
        let ver = format!("{}:{:016x}", text.len(), hasher.finish());
        let key = (slot.to_owned(), ver, dark);
        if let Ok(mut cache) = self.md_cache.try_borrow_mut()
            && let Some(hit) = cache.get(&key)
        {
            return hit;
        }
        if let Ok(active) = self.active_md.try_borrow()
            && let Some((active_key, val)) = active.as_ref()
            && *active_key == key
        {
            return Arc::clone(val);
        }
        let compiled = Arc::new(super::documents::CompiledMarkdown::compile(text, 0, dark));
        if text.len() <= 512 * 1024 {
            if let Ok(mut cache) = self.md_cache.try_borrow_mut() {
                let est_bytes = text.len().saturating_mul(4).max(1024);
                cache.insert(key, Arc::clone(&compiled), est_bytes);
            }
        } else if let Ok(mut active) = self.active_md.try_borrow_mut() {
            *active = Some((key, Arc::clone(&compiled)));
        }
        compiled
    }

    /// 按需求 ID 读取预聚合的 `RequirementSummary`。
    pub(in crate::preview) fn summary(&self, id: &str) -> Option<&RequirementSummary> {
        self.data.summaries.get(id)
    }

    /// 读取当前预取的 `handoff.md` 内容。
    pub(in crate::preview) fn cached_handoff(&self, id: &str) -> Option<&str> {
        self.data.handoff_cache.get(id)?.as_deref()
    }

    /// 读取当前预取的 `原始需求.md` 内容。
    pub(in crate::preview) fn cached_original(&self, id: &str) -> Option<&str> {
        self.data.original_cache.get(id)?.as_deref()
    }

    /// 读取当前预取的三层产物信息。
    pub(in crate::preview) fn cached_artifacts(&self, id: &str) -> Option<&RequirementArtifacts> {
        self.data.artifacts_cache.get(id)
    }

    /// 读取已缓存的需求业务版本台账。
    pub(in crate::preview) fn cached_spec_versions(
        &self,
        id: &str,
    ) -> Option<&gitspace_domain::spec_versions::SpecVersionLedger> {
        self.data.spec_versions_cache.get(id)
    }

    /// 读取已缓存的第二层结构化交接状态。
    pub(in crate::preview) fn cached_handoff_state(
        &self,
        id: &str,
    ) -> Option<&gitspace_application::handoff::HandoffState> {
        self.data.handoff_state_cache.get(id)
    }

    /// 读取已缓存的交接过期评估结果。
    pub(in crate::preview) fn cached_handoff_staleness(
        &self,
        id: &str,
    ) -> Option<&gitspace_application::handoff::HandoffStaleness> {
        self.data.handoff_staleness_cache.get(id)
    }

    /// 读取某需求指定仓库的最新检查点（最新在前匹配）。
    pub(in crate::preview) fn latest_checkpoint_for(
        &self,
        req_id: &str,
        repo: &str,
    ) -> Option<&gitspace_domain::checkpoints::CheckpointEntry> {
        self.data
            .checkpoints_cache
            .get(req_id)?
            .iter()
            .rev()
            .find(|c| c.repo == repo)
    }

    /// 读取需求对应的待审立项草案（`Action::Adopt`）。
    pub(in crate::preview) fn adopt_draft(&self, id: &str) -> Option<&Proposal> {
        self.data
            .book
            .drafts
            .values()
            .find(|d| d.action == Action::Adopt && d.id == id)
    }

    /// 实时同步「默认需求工作流模式」配置与来源（供设置变更后立即刷新新建表单默认值）。
    pub(in crate::preview) fn set_workflow_mode(
        &mut self,
        mode: gitspace_domain::policy::WorkflowMode,
        source: String,
    ) {
        self.data.workflow_mode = mode;
        self.data.workflow_mode_source = source;
    }

    /// 实时同步「需求立项必须人工审核」配置与来源（供设置变更后立即刷新提示条）。
    pub(in crate::preview) fn set_approval_policy(&mut self, manual: bool, source: String) {
        self.data.require_manual_approval = manual;
        self.data.approval_policy_source = source;
    }

    /// 返回严格去重后的 5 桶需求与草案统计（主记录与附着草案绝不重复累加）。
    pub(in crate::preview) fn requirement_counts(&self) -> RequirementCounts {
        compute_requirement_counts(
            &self.data.shelf.library.pages,
            &self.data.book.drafts,
            &self.data.summaries,
            &self.data.worktree_reqs,
        )
    }

    /// 计算供空间事件总线投影使用的轻量计数 `(triage, drafts, idle_wts, active)`。
    pub(in crate::preview) fn projection_counts(&self) -> (usize, usize, usize, usize) {
        let counts = self.requirement_counts();
        let idle_wts = self
            .data
            .summaries
            .values()
            .map(|s| s.idle_worktree_count)
            .sum();
        (
            counts.triage,
            counts.total_drafts(),
            idle_wts,
            counts.active(),
        )
    }

    /// 返回当前生效的多选标签筛选个数。
    pub(in crate::preview) fn tag_filter_count(&self) -> usize {
        self.query.tags.len()
    }

    /// 清空全部标签筛选条件并刷新列表。
    pub(in crate::preview) fn clear_tag_filters(&mut self, cx: &App) {
        self.query.tags.clear();
        self.update(cx);
    }

    /// 返回指定需求的受管工作树健康与恢复诊断列表（只读缓存，渲染层零 I/O）。
    pub(in crate::preview) fn recovery_for(&self, id: &str) -> &[RepoRecoveryInfo] {
        self.data
            .recovery_cache
            .get(id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 返回当前选中需求项的 `(编号, 状态标签)` 轻量摘要。
    pub(in crate::preview) fn selected_summary(&self) -> Option<(String, String)> {
        let cur = self.active_focus()?;
        let entry = self.entries.iter().find(|e| e.focus == cur)?;
        let label = if entry.bucket == WorkBucket::Ready && entry.state_raw == "new" {
            "已立项".to_owned()
        } else {
            entry.state_label.clone()
        };
        Some((entry.id.clone(), label))
    }

    /// 返回当前文档库根路径。
    pub(in crate::preview) fn vault_root_path(&self) -> &Path {
        self.data.vault.root()
    }

    /// 当前列表高亮焦点（统一映射文档/草稿与工作树聚合需求）。
    pub(in crate::preview) fn active_focus(&self) -> Option<ItemFocus> {
        if let Some(id) = &self.selected_worktree {
            Some(ItemFocus::Worktree(id.clone()))
        } else {
            self.current.clone().map(ItemFocus::Saved)
        }
    }

    /// 当前选中的需求 ID（文档、草稿或未建档工作树）。
    pub(in crate::preview) fn active_req_id(&self) -> Option<String> {
        if let Some(id) = &self.selected_worktree {
            return Some(id.clone());
        }
        match &self.current {
            Some(Focus::Page(id, _)) => Some(id.clone()),
            Some(Focus::Draft(tok)) => self.data.book.drafts.get(tok).map(|d| d.id.clone()),
            None => None,
        }
    }

    /// 当前选中的仅工作树需求（未建档）。
    pub(in crate::preview) fn worktree_req(&self) -> Option<&DiscoveredReq> {
        let id = self.selected_worktree.as_deref()?;
        self.data.worktree_reqs.get(id)
    }

    /// 定位并选中指定需求 ID（优先已建档文档，其次活跃工作树聚合需求）。
    pub(in crate::preview) fn select_id(&mut self, id: &str, cx: &App) -> bool {
        if self.inline_editor.is_some() {
            return false;
        }
        if let Some(page) = self.data.shelf.library.pages.get(id) {
            let round = page.document.round.unwrap_or_default();
            self.query.queue = WorkQueueFilter::All;
            self.query.clear_extra_filters();
            self.query.search.clear();
            self.view_mode = WorkViewMode::Workbench;
            self.selected_worktree = None;
            self.current = Some(Focus::Page(id.to_owned(), round));
            self.form = None;
            self.review = None;
            self.changes = None;
            self.delivery_error = None;
            self.active_tab = WorkTab::Spec;
            self.update(cx);
            self.unfold_selected();
            self.rebuild_tree(cx);
            true
        } else if self.data.worktree_reqs.contains_key(id) {
            self.query.queue = WorkQueueFilter::All;
            self.query.clear_extra_filters();
            self.query.search.clear();
            self.view_mode = WorkViewMode::Workbench;
            self.current = None;
            self.selected_worktree = Some(id.to_owned());
            self.form = None;
            self.review = None;
            self.changes = None;
            self.delivery_error = None;
            self.active_tab = WorkTab::Spec;
            self.update(cx);
            self.unfold_selected();
            self.rebuild_tree(cx);
            true
        } else {
            false
        }
    }

    /// 只读策略核对不持有未保存的表单。
    pub(in crate::preview) fn has_form(&self) -> bool {
        self.form.is_some() || self.inline_editor.is_some()
    }

    /// 同步搜索框文本与领域层 `WorkQuery`，并重算列表/分组行与筛选选项集合。
    pub(in crate::preview) fn update(&mut self, cx: &App) {
        self.query.search = self.search.read(cx).value().to_string();
        let mut rows = vec![];
        let mut tag_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut repos_set: BTreeSet<String> = BTreeSet::new();
        let mut years_set: BTreeSet<String> = BTreeSet::new();

        for draft in self.data.book.drafts.values() {
            if matches!(draft.action, Action::Adopt | Action::Conclude)
                && self.data.shelf.library.pages.contains_key(&draft.id)
            {
                // 已存在原文档的 `Adopt`/`Conclude` 草案归属于原需求，不作为独立列表行重复计数。
                continue;
            }
            for tag in &draft.tags {
                let norm = tag.to_lowercase();
                tag_counts
                    .entry(norm)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
            let repos: Vec<String> = draft.tasks.keys().cloned().collect();
            for r in &repos {
                repos_set.insert(r.clone());
            }
            rows.push(Entry {
                focus: ItemFocus::Saved(Focus::Draft(draft.token)),
                title: if draft.title.trim().is_empty() {
                    "未命名草稿".into()
                } else {
                    draft.title.clone()
                },
                id: draft.id.clone(),
                state_raw: "draft".into(),
                state_label: "草稿".into(),
                governance: Some(GovernanceMode::Triage),
                rel_path: None,
                tags: draft.tags.clone(),
                year: extract_req_year(None, &draft.id),
                repos,
                has_pending_draft: false,
                wt_count: 0,
                idle_wt_count: 0,
                drift_count: 0,
                is_blocked: false,
                bucket: WorkBucket::Triage,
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
            let summary = self.data.summaries.get(id);
            let raw_state = d.state.as_deref().unwrap_or("new");
            let state_label = requirement_state_label(raw_state).to_owned();
            let mut item_repos: BTreeSet<String> = BTreeSet::new();
            if let Some(s) = summary {
                for r in &s.assigned_repos {
                    item_repos.insert(r.clone());
                }
                for w in &s.worktrees {
                    item_repos.insert(w.repo.clone());
                }
            } else if let Some(req) = self.data.worktree_reqs.get(id) {
                for w in &req.worktrees {
                    item_repos.insert(w.repo.clone());
                }
            }
            let repos_vec: Vec<String> = item_repos.into_iter().collect();
            for r in &repos_vec {
                repos_set.insert(r.clone());
            }
            let year = summary
                .and_then(|s| s.year.clone())
                .or_else(|| extract_req_year(Some(&p.path), id));
            if let Some(ref y) = year {
                years_set.insert(y.clone());
            }
            for tag in &d.tags {
                let norm = tag.to_lowercase();
                tag_counts
                    .entry(norm)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
            let wt_count = summary.map(|s| s.worktrees.len()).unwrap_or_else(|| {
                self.data
                    .worktree_reqs
                    .get(id)
                    .map_or(0, |r| r.worktrees.len())
            });
            let idle_wt_count = summary.map_or(0, |s| s.idle_worktree_count);
            let drift_count = summary.map_or(0, |s| s.drift_warnings.len());
            let is_blocked = summary.is_some_and(|s| s.block_drift_count > 0)
                || (d.project.is_some() && !self.data.approved.contains(id));
            let has_pending_draft =
                d.project.is_none() && summary.is_some_and(|s| s.plan_draft.is_some());
            let governance = summary.map(|s| s.governance);
            let bucket = classify_work_item(&WorkItemMeta {
                id: id.clone(),
                title: d.title.clone(),
                slug: d.slug.clone(),
                state: raw_state.to_owned(),
                governance,
                is_draft: false,
                has_pending_draft,
                is_blocked,
                year: year.clone(),
                tags: d.tags.clone(),
                repos: repos_vec.clone(),
                worktree_count: wt_count,
                dirty_worktrees: 0,
                idle_worktrees: idle_wt_count,
            });
            req_rows.push(Entry {
                focus: ItemFocus::Saved(Focus::Page(id.clone(), d.round.unwrap_or_default())),
                title: d.title.clone(),
                id: id.clone(),
                state_raw: raw_state.to_owned(),
                state_label,
                governance,
                rel_path: Some(p.path.clone()),
                tags: d.tags.clone(),
                year,
                repos: repos_vec,
                has_pending_draft,
                wt_count,
                idle_wt_count,
                drift_count,
                is_blocked,
                bucket,
            });
        }

        for (id, req) in &self.data.worktree_reqs {
            if seen_ids.contains(id) {
                continue;
            }
            let summary = self.data.summaries.get(id);
            let repos_vec: Vec<String> = req
                .worktrees
                .iter()
                .map(|w| w.repo.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            for r in &repos_vec {
                repos_set.insert(r.clone());
            }
            let year = extract_req_year(None, id);
            if let Some(ref y) = year {
                years_set.insert(y.clone());
            }
            req_rows.push(Entry {
                focus: ItemFocus::Worktree(id.clone()),
                title: req.title.clone(),
                id: id.clone(),
                state_raw: "new".into(),
                state_label: "未建档".into(),
                governance: Some(GovernanceMode::Triage),
                rel_path: None,
                tags: Vec::new(),
                year,
                repos: repos_vec,
                has_pending_draft: false,
                wt_count: req.worktrees.len(),
                idle_wt_count: summary.map_or(0, |s| s.idle_worktree_count),
                drift_count: summary.map_or(0, |s| s.drift_warnings.len()),
                is_blocked: false,
                bucket: WorkBucket::Triage,
            });
        }

        req_rows.sort_by(|a, b| b.id.cmp(&a.id));
        rows.extend(req_rows);

        let mut available: Vec<(String, usize)> = tag_counts.into_values().collect();
        available.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.available_tags = available;
        self.available_repos = repos_set.into_iter().collect();
        let mut years: Vec<String> = years_set.into_iter().collect();
        years.sort_by(|a, b| b.cmp(a));
        self.available_years = years;

        let valid_tags: BTreeSet<String> = self
            .available_tags
            .iter()
            .map(|(t, _)| t.to_lowercase())
            .collect();
        self.query.tags.retain(|k| valid_tags.contains(k));
        if self
            .query
            .repo
            .as_ref()
            .is_some_and(|r| !self.available_repos.contains(r))
        {
            self.query.repo = None;
        }
        if self
            .query
            .year
            .as_ref()
            .is_some_and(|y| !self.available_years.contains(y))
        {
            self.query.year = None;
        }

        rows.retain(|e| {
            let dirty_wts = self.data.summaries.get(&e.id).map_or(0, |s| {
                s.worktrees
                    .iter()
                    .filter(|w| w.dirty_count > 0 || w.untracked_count > 0)
                    .count()
            });
            let meta = WorkItemMeta {
                id: e.id.clone(),
                title: e.title.clone(),
                slug: self
                    .data
                    .shelf
                    .library
                    .pages
                    .get(&e.id)
                    .and_then(|p| p.document.slug.clone()),
                state: e.state_raw.clone(),
                governance: e.governance,
                is_draft: e.state_raw == "draft",
                has_pending_draft: e.has_pending_draft,
                is_blocked: e.is_blocked,
                year: e.year.clone(),
                tags: e.tags.clone(),
                repos: e.repos.clone(),
                worktree_count: e.wt_count,
                dirty_worktrees: dirty_wts,
                idle_worktrees: e.idle_wt_count,
            };
            matches_query(&meta, &self.query)
        });

        let cur = self.active_focus();
        let panel_open = self.form.is_some()
            || self.inline_editor.is_some()
            || self.review.is_some()
            || self.changes.is_some();
        if !panel_open && !rows.iter().any(|r| Some(&r.focus) == cur.as_ref()) {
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

    /// 依据当前过滤结果、分组方式与折叠状态重建可视行。
    pub(in crate::preview) fn rebuild_tree(&mut self, cx: &App) {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.tree_rows = build_work_rows(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            self.query.group_by,
            &self.folded_dirs,
            searching,
        );
        self.locate();
    }

    /// 展开当前选中项所属的所有祖先目录。
    pub(in crate::preview) fn unfold_selected(&mut self) {
        if self.query.group_by != WorkGroupBy::DirectoryTree {
            return;
        }
        let Some(cur) = self.active_focus() else {
            return;
        };
        let Some(entry_idx) = self.entries.iter().position(|e| e.focus == cur) else {
            return;
        };
        let full = build_work_rows(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            WorkGroupBy::DirectoryTree,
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

    /// 收集当前可见需求集合下的全部目录/分组键（供一键折叠全部）。
    pub(in crate::preview) fn all_dir_keys(&self) -> BTreeSet<String> {
        build_work_rows(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            self.query.group_by,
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

    /// 保留同一对象在列表中的滚动位置。
    pub(in crate::preview) fn locate(&self) {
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
    pub(in crate::preview) fn page(&self) -> Option<&Arc<Page>> {
        let Focus::Page(id, round) = self.current.as_ref()? else {
            return None;
        };
        self.data
            .shelf
            .library
            .pages
            .get(id)
            .filter(|p| p.document.round.unwrap_or_default() == *round)
    }

    /// 当前选择的草稿。
    pub(in crate::preview) fn draft(&self) -> Option<&Proposal> {
        let Focus::Draft(token) = self.current.as_ref()? else {
            return None;
        };
        self.data.book.drafts.get(token)
    }

    /// 首页搜索不抢占正在输入的正文。
    pub(in crate::preview) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if self.form.is_none() && self.inline_editor.is_none() && self.changes.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx)
        }
    }

    /// 底部明确区分草稿、计划和已确认的需求。
    pub(in crate::preview) fn status(&self) -> String {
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
        if self.form.is_some() || self.inline_editor.is_some() {
            return "正在编辑 · 暂存或保存后生效".into();
        }
        if let Some(message) = &self.data.shelf.warning {
            return format!("{message} · 请在文档页核对");
        }
        let (triage, drafts, idle, _) = self.projection_counts();
        format!(
            "{} 条可见  ·  待分诊 {triage}  ·  草稿 {drafts}  ·  闲置树 {idle}",
            self.entries.len(),
        )
    }
}
